//! Where a file another bot passed lands for the bot that receives it: `inbox/<from>/<assignment>/<name>` inside a folder that
//! is the receiver's alone (pinned Node server/host/handoff-inbox.ts).
//!
//! Security: the receiver can write in the folder that holds its inbox, so it can swap the inbox or any folder in it for a
//! link. Every folder from the checked `task-workspaces` handle down is opened relative to the one before it without
//! following a link, so a swap refuses the delivery or the read; nothing is resolved afterwards by name.
use rustix::fs::{
    AtFlags, FileType, Mode, OFlags, fchmod, mkdirat, openat, renameat, statat, unlinkat,
};
use rustix::io::Errno;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use unicode_normalization::UnicodeNormalization;

use crate::workspace::folder::{DIR, selected_dir};

pub(super) const INBOX_FOLDER: &str = "inbox";
const APP_FILES_PART: &str = "apps";
const PART_MAX: usize = 48;
const NAME_MAX_BYTES: usize = 200;

fn windows_device(text: &str) -> bool {
    let lower = text.to_lowercase();
    let at = |prefix: &str, digits: bool| {
        let Some(rest) = lower.strip_prefix(prefix) else {
            return false;
        };
        let rest = if digits {
            let mut characters = rest.chars();
            match characters.next() {
                Some('1'..='9' | '¹' | '²' | '³') => characters.as_str(),
                _ => return false,
            }
        } else {
            rest
        };
        rest.is_empty() || rest.starts_with('.')
    };
    ["con", "prn", "aux", "nul"]
        .iter()
        .any(|name| at(name, false))
        || at("com", true)
        || at("lpt", true)
}

fn slug(value: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for character in value.nfkd().collect::<String>().to_lowercase().chars() {
        if character.is_ascii_lowercase() || character.is_ascii_digit() {
            if gap && !out.is_empty() {
                out.push('-');
            }
            gap = false;
            out.push(character);
        } else {
            gap = true;
        }
    }
    out.chars()
        .take(PART_MAX)
        .collect::<String>()
        .trim_matches('-')
        .to_owned()
}

/// One lowercase path part from a bot's name, or from its id when the name leaves nothing.
pub(crate) fn sender_part(name: &str, bot_id: &str) -> String {
    let mut part = slug(name);
    if part.is_empty() {
        part = slug(bot_id);
    }
    if part.is_empty() {
        part = "teammate".to_owned();
    }
    if windows_device(&part) || part == APP_FILES_PART {
        format!("bot-{part}")
    } else {
        part
    }
}

/// Files returned with a result land beside the ones sent with the assignment, never among them.
pub(crate) fn assignment_part(assignment_id: &str, returned: bool) -> String {
    let clean: String = assignment_id
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
        .take(PART_MAX)
        .collect();
    let clean = if clean.is_empty() {
        "assignment".to_owned()
    } else {
        clean
    };
    format!("{clean}{}", if returned { "-returned" } else { "" })
}

fn cut_to_bytes(text: &str, max: usize) -> String {
    let mut out = String::new();
    for character in text.chars() {
        if out.len() + character.len_utf8() > max {
            break;
        }
        out.push(character);
    }
    out
}

/// A display name as one file name: no separators, control characters, brackets, quotes or leading dots, no name Windows
/// keeps for a device, and at most 200 bytes with the extension kept.
pub(crate) fn file_name(name: &str) -> String {
    let normalized: String = name.nfkc().collect();
    let mut flat = String::new();
    let mut space = false;
    for character in normalized.chars() {
        let kept = if matches!(character, '\\' | '/') {
            '_'
        } else if character.is_alphanumeric()
            || matches!(
                character,
                ' ' | '.' | '_' | '(' | ')' | '+' | '@' | ',' | '-'
            )
        {
            character
        } else {
            '_'
        };
        if kept == ' ' {
            if !space {
                flat.push(' ');
            }
            space = true;
        } else {
            space = false;
            flat.push(kept);
        }
    }
    let flat = flat.trim_matches(' ').trim_start_matches('.').to_owned();
    let extension = match flat.rfind('.') {
        Some(at) if at > 0 => {
            let candidate = &flat[at..];
            let digits = &candidate[1..];
            if (1..=10).contains(&digits.len())
                && digits.bytes().all(|byte| byte.is_ascii_alphanumeric())
            {
                candidate.to_owned()
            } else {
                String::new()
            }
        }
        _ => String::new(),
    };
    let stem = flat[..flat.len() - extension.len()].trim_end_matches(['.', ' ']);
    let stem = cut_to_bytes(stem, NAME_MAX_BYTES - extension.len());
    let stem = if stem.is_empty() {
        "file".to_owned()
    } else {
        stem
    };
    let joined = format!("{stem}{extension}");
    if windows_device(&joined) {
        format!("_{joined}")
    } else {
        joined
    }
}

/// Names as they land in one folder: a second file of the same name gets `-2`, case-insensitively.
pub(crate) fn file_names(names: &[String]) -> Vec<String> {
    let mut taken = std::collections::HashSet::new();
    names
        .iter()
        .map(|raw| {
            let name = file_name(raw);
            let (stem, extension) = match name.rfind('.') {
                Some(at)
                    if at > 0
                        && name[at..].len() <= 11
                        && name[at + 1..]
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric())
                        && at + 1 < name.len() =>
                {
                    (name[..at].to_owned(), name[at..].to_owned())
                }
                _ => (name.clone(), String::new()),
            };
            let mut candidate = name;
            let mut n = 2;
            while taken.contains(&candidate.to_lowercase()) {
                candidate = format!("{stem}-{n}{extension}");
                n += 1;
            }
            taken.insert(candidate.to_lowercase());
            candidate
        })
        .collect()
}

/// A copy's place as the receiver reads it from its conversation's own folder.
pub(crate) fn display_path(from: &str, assignment: &str, name: &str) -> String {
    format!("{INBOX_FOLDER}/{from}/{assignment}/{name}")
}

pub(crate) fn folder_of(root: &Path, from: &str, assignment: &str) -> PathBuf {
    root.join(INBOX_FOLDER).join(from).join(assignment)
}

fn open_folder(parent: &File, name: &str, make: Option<u32>) -> io::Result<File> {
    if let Some(mode) = make {
        match mkdirat(parent, name, Mode::from_raw_mode(mode as _)) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(error) => return Err(error.into()),
        }
    }
    openat(parent, name, DIR, Mode::empty())
        .map(File::from)
        .map_err(|_| io::Error::other(format!("{name} is not a folder")))
}

/// Copies `source` (already opened, in the attachment store) into the inbox place and answers the path it landed at. A file
/// already there under that name is replaced: the caller decides whether a delivery is a repeat, and skips those.
pub(crate) fn place(
    root: &Path,
    (from, assignment): (&str, &str),
    shared: bool,
    source: &mut File,
    file: &str,
) -> io::Result<PathBuf> {
    let (mut folder, canonical) = selected_dir(root)
        .map_err(|_| io::Error::other(format!("{} is not a folder", root.display())))?;
    let mode = if shared { 0o755 } else { 0o700 };
    for part in [INBOX_FOLDER, from, assignment] {
        folder = open_folder(&folder, part, Some(mode))?;
    }
    let target_name = file_name(file);
    match statat(&folder, target_name.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::Directory => {
            return Err(io::Error::other(format!("{target_name} is a folder")));
        }
        _ => {}
    }
    let partial = format!(".{}.part", uuid::Uuid::new_v4().simple());
    let mut copy = File::from(openat(
        &folder,
        partial.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?);
    let landed = (|| {
        io::copy(source, &mut copy)?;
        copy.flush()?;
        fchmod(
            &copy,
            Mode::from_raw_mode(if shared { 0o644 } else { 0o600 }),
        )?;
        renameat(&folder, partial.as_str(), &folder, target_name.as_str())?;
        Ok::<(), io::Error>(())
    })();
    if landed.is_err() {
        let _ = unlinkat(&folder, partial.as_str(), AtFlags::empty());
    }
    landed?;
    Ok(folder_of(&canonical, from, assignment).join(target_name))
}

/// A file of the conversation's inbox, opened.
pub(crate) struct OpenedInbox {
    pub file: File,
    pub bytes: u64,
    pub name: String,
    pub path: PathBuf,
}

/// `inbox`'s refusal that is not "not here": the file is over `max`.
pub(crate) struct TooLarge(pub String);

fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn resolve(base: &Path, wanted: &str) -> PathBuf {
    lexical(&base.join(wanted))
}

/// The inbox's handle and its path under the real task-workspaces folder, or `None` while any folder down to it is missing
/// or is a link.
fn literal_inbox(
    task_workspaces: &Path,
    bot: &str,
    thread: &str,
) -> Option<(File, PathBuf, PathBuf)> {
    if !valid_id(bot) || !valid_id(thread) {
        return None;
    }
    let (mut folder, mut real) = selected_dir(task_workspaces).ok()?;
    for part in [bot, thread, INBOX_FOLDER] {
        folder = openat(&folder, part, DIR, Mode::empty())
            .map(File::from)
            .ok()?;
        real.push(part);
    }
    Some((
        folder,
        real,
        task_workspaces.join(bot).join(thread).join(INBOX_FOLDER),
    ))
}

/// Opens a file of the conversation's inbox, or answers `Ok(None)` when `requested` is not one. Relative paths are read from the
/// conversation's folder (`inbox/...`) or from the inbox itself; an absolute one must spell the inbox. Each folder is opened
/// without following a link, so a swap during the read fails it, and the file is opened without following one too.
pub(crate) fn open(
    task_workspaces: &Path,
    (bot, thread): (&str, &str),
    requested: &str,
    max: u64,
) -> Result<Option<OpenedInbox>, TooLarge> {
    let wanted = requested.trim();
    let Some((handle, root, spelled)) = literal_inbox(task_workspaces, bot, thread) else {
        return Ok(None);
    };
    let urlish = wanted.split_once("://").is_some_and(|(scheme, _)| {
        !scheme.is_empty()
            && scheme
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
    });
    if wanted.is_empty() || wanted.contains('\0') || urlish {
        return Ok(None);
    }
    let mut candidates: Vec<PathBuf> = if wanted.starts_with('/') {
        let absolute = lexical(Path::new(wanted));
        let mut found = vec![absolute.clone()];
        if let Ok(inside) = absolute.strip_prefix(&spelled) {
            found.push(root.join(inside));
        }
        found
    } else {
        vec![
            resolve(root.parent().unwrap_or(&root), wanted),
            resolve(&root, wanted),
        ]
    };
    candidates.dedup();
    for candidate in candidates {
        let Ok(inside) = candidate.strip_prefix(&root) else {
            continue;
        };
        let parts: Vec<&std::ffi::OsStr> = inside.iter().collect();
        let Some((last, folders)) = parts.split_last() else {
            continue;
        };
        let mut folder = match handle.try_clone() {
            Ok(folder) => folder,
            Err(_) => continue,
        };
        let mut real = true;
        for part in folders {
            match openat(&folder, *part, DIR, Mode::empty()) {
                Ok(next) => folder = File::from(next),
                Err(_) => {
                    real = false;
                    break;
                }
            }
        }
        if !real {
            continue;
        }
        let Ok(file) = openat(
            &folder,
            *last,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) else {
            continue;
        };
        let file = File::from(file);
        let Ok(opened) = file.metadata() else {
            continue;
        };
        if !opened.is_file() {
            continue;
        }
        let name = last.to_string_lossy().into_owned();
        if opened.len() > max {
            return Err(TooLarge(format!("{name} exceeds {max} bytes")));
        }
        return Ok(Some(OpenedInbox {
            file,
            bytes: opened.len(),
            name,
            path: candidate,
        }));
    }
    Ok(None)
}

/// Removes a delivered copy, by the resolved path it landed at, and the folders it leaves empty, up to but not including
/// `inbox`'s parent. Only a path that has an `inbox` folder in it, reached through real folders, is touched.
pub(crate) fn remove_copy(path: &Path) {
    let parts: Vec<&std::ffi::OsStr> = path.iter().collect();
    let Some(at) = parts.iter().rposition(|part| *part == INBOX_FOLDER) else {
        return;
    };
    if at < 1 || at + 1 >= parts.len() {
        return;
    }
    let home: PathBuf = parts[..at].iter().collect();
    let Ok((mut folder, real)) = selected_dir(&home) else {
        return;
    };
    if real != home {
        return;
    }
    let mut chain = vec![];
    for part in &parts[at..parts.len() - 1] {
        match openat(&folder, *part, DIR, Mode::empty()) {
            Ok(next) => {
                chain.push((folder, *part));
                folder = File::from(next);
            }
            Err(_) => return,
        }
    }
    let _ = unlinkat(&folder, parts[parts.len() - 1], AtFlags::empty());
    while let Some((parent, name)) = chain.pop() {
        if unlinkat(&parent, name, AtFlags::REMOVEDIR).is_err() {
            return;
        }
    }
}

/// Removes a conversation's whole inbox folder, when it is a real folder; a link there is removed as a link.
pub(crate) fn remove_inbox(conversation_folder: &Path) {
    let Ok((folder, _)) = selected_dir(conversation_folder) else {
        return;
    };
    match statat(&folder, INBOX_FOLDER, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::Directory => {
            if let Ok(inside) = openat(&folder, INBOX_FOLDER, DIR, Mode::empty()) {
                remove_all(&File::from(inside));
            }
            let _ = unlinkat(&folder, INBOX_FOLDER, AtFlags::REMOVEDIR);
        }
        Ok(_) => {
            let _ = unlinkat(&folder, INBOX_FOLDER, AtFlags::empty());
        }
        Err(_) => {}
    }
}

fn remove_all(folder: &File) {
    let Ok(listing) = rustix::fs::Dir::read_from(folder) else {
        return;
    };
    for entry in listing.flatten() {
        let name = entry.file_name().to_owned();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        if entry.file_type() == FileType::Directory {
            if let Ok(inside) = openat(folder, name.as_c_str(), DIR, Mode::empty()) {
                remove_all(&File::from(inside));
            }
            let _ = unlinkat(folder, name.as_c_str(), AtFlags::REMOVEDIR);
        } else {
            let _ = unlinkat(folder, name.as_c_str(), AtFlags::empty());
        }
    }
}

#[cfg(test)]
fn read_all(mut file: File) -> Vec<u8> {
    use std::io::Read;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn parts_and_names_follow_the_pinned_rules() {
        assert_eq!(sender_part("Walk Bot!", "b1"), "walk-bot");
        assert_eq!(sender_part("!!!", "Bot_9"), "bot-9");
        assert_eq!(sender_part("", ""), "teammate");
        assert_eq!(sender_part("CON", "x"), "bot-con");
        assert_eq!(sender_part("Apps", "x"), "bot-apps");
        assert_eq!(assignment_part("a/b?c", true), "abc-returned");
        assert_eq!(assignment_part("//", false), "assignment");
        assert_eq!(file_name("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(file_name("  .hidden.txt "), "hidden.txt");
        assert_eq!(file_name("a<b>c.md"), "a_b_c.md");
        assert_eq!(file_name("nul.txt"), "_nul.txt");
        assert_eq!(file_name("..."), "file");
        assert_eq!(file_name("a  b.tar.gz"), "a b.tar.gz");
        assert_eq!(
            file_name(&format!("{}.pdf", "é".repeat(150))).len(),
            200 - 4 + 4
        );
        assert_eq!(
            file_names(&[
                "a.txt".into(),
                "A.txt".into(),
                "a-2.txt".into(),
                "a.txt".into()
            ]),
            ["a.txt", "A-2.txt", "a-2-2.txt", "a-3.txt"]
        );
    }

    fn house() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("task-workspaces/bot1/thread1")).unwrap();
        dir
    }

    fn source(dir: &Path, bytes: &[u8]) -> File {
        let path = dir.join("stored.txt");
        std::fs::write(&path, bytes).unwrap();
        File::open(path).unwrap()
    }

    #[test]
    fn a_copy_lands_private_and_is_read_back_and_removed() {
        let dir = house();
        let root = dir.path().join("task-workspaces/bot1/thread1");
        let mut from = source(dir.path(), b"hello");
        let landed = place(&root, ("walk", "asg"), false, &mut from, "a.txt").unwrap();
        assert!(landed.ends_with("inbox/walk/asg/a.txt"));
        assert_eq!(
            std::fs::metadata(&landed).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(landed.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let read = open(
            &dir.path().join("task-workspaces"),
            ("bot1", "thread1"),
            "inbox/walk/asg/a.txt",
            100,
        )
        .ok()
        .flatten()
        .unwrap();
        assert_eq!(read_all(read.file), b"hello");
        let by_path = open(
            &dir.path().join("task-workspaces"),
            ("bot1", "thread1"),
            landed.to_str().unwrap(),
            100,
        )
        .ok()
        .flatten();
        assert!(by_path.is_some());
        remove_copy(&landed);
        assert!(
            !root.join("inbox").exists(),
            "the empty folders go with the copy"
        );
    }

    #[test]
    fn a_link_in_the_way_refuses_the_delivery_and_the_read() {
        let dir = house();
        let root = dir.path().join("task-workspaces/bot1/thread1");
        let outside = dir.path().join("elsewhere");
        std::fs::create_dir_all(outside.join("asg")).unwrap();
        std::fs::create_dir_all(root.join("inbox")).unwrap();
        symlink(&outside, root.join("inbox/walk")).unwrap();
        let mut from = source(dir.path(), b"x");
        assert!(place(&root, ("walk", "asg"), false, &mut from, "a.txt").is_err());
        assert!(
            std::fs::read_dir(outside.join("asg"))
                .unwrap()
                .next()
                .is_none(),
            "nothing went through the link"
        );
        std::fs::write(outside.join("asg/a.txt"), b"secret").unwrap();
        assert!(
            open(
                &dir.path().join("task-workspaces"),
                ("bot1", "thread1"),
                "inbox/walk/asg/a.txt",
                100
            )
            .ok()
            .flatten()
            .is_none()
        );
        std::fs::remove_dir_all(root.join("inbox")).unwrap();
        std::fs::write(outside.join("real.txt"), b"s").unwrap();
        std::fs::create_dir_all(root.join("inbox")).unwrap();
        symlink(outside.join("real.txt"), root.join("inbox/file.txt")).unwrap();
        assert!(
            open(
                &dir.path().join("task-workspaces"),
                ("bot1", "thread1"),
                "inbox/file.txt",
                100
            )
            .ok()
            .flatten()
            .is_none(),
            "a link as the file is not followed"
        );
    }

    #[test]
    fn a_folder_of_the_name_and_a_whole_inbox_that_is_a_link_are_refused() {
        let dir = house();
        let root = dir.path().join("task-workspaces/bot1/thread1");
        std::fs::create_dir_all(root.join("inbox/walk/asg/a.txt")).unwrap();
        let mut from = source(dir.path(), b"x");
        assert!(place(&root, ("walk", "asg"), false, &mut from, "a.txt").is_err());
        std::fs::remove_dir_all(root.join("inbox")).unwrap();
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        symlink(&elsewhere, root.join("inbox")).unwrap();
        let mut again = source(dir.path(), b"x");
        assert!(place(&root, ("walk", "asg"), false, &mut again, "a.txt").is_err());
        assert!(std::fs::read_dir(&elsewhere).unwrap().next().is_none());
        remove_inbox(&root);
        assert!(
            root.join("inbox").symlink_metadata().is_err(),
            "a link there is removed as a link"
        );
        assert!(elsewhere.exists());
    }

    #[test]
    fn outside_paths_and_oversized_files_are_not_opened() {
        let dir = house();
        let tasks = dir.path().join("task-workspaces");
        let root = tasks.join("bot1/thread1");
        let mut from = source(dir.path(), b"0123456789");
        place(&root, ("walk", "asg"), false, &mut from, "a.txt").unwrap();
        for wanted in [
            "../a.txt",
            "inbox/../../x",
            "/etc/passwd",
            "http://x/inbox/walk/asg/a.txt",
            "",
            "inbox/walk/asg",
        ] {
            assert!(
                open(&tasks, ("bot1", "thread1"), wanted, 100)
                    .ok()
                    .flatten()
                    .is_none(),
                "{wanted}"
            );
        }
        assert!(open(&tasks, ("bot1", "thread1"), "inbox/walk/asg/a.txt", 5).is_err());
        assert!(
            open(&tasks, ("bot1/..", "thread1"), "inbox/walk/asg/a.txt", 100)
                .ok()
                .flatten()
                .is_none()
        );
    }
}
