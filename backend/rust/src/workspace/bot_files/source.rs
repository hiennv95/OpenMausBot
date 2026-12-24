//! The files a bot may send from, opened (pinned Node server/bot-attachment.ts `openSource` and server/message-file.ts
//! `openMessageFile`): its own folders, its conversation's inbox of received files, the stored files of that conversation, and
//! one a turn saved at a place the person named.
//!
//! Where Node resolves a name and opens the result by name, a swap in between could lead the open elsewhere; here every folder
//! of the checked path is opened relative to the one before it without following a link, and the file the same.
use rustix::fs::{Mode, OFlags, openat};
use std::fs::File;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use super::inbox;
use crate::workspace::folder::DIR;
use crate::workspace::history::message_file::{
    SECRET_WORDS, in_secret_folder_path, requested_path, too_large_words, user_tag_name,
};

/// How much an opened file may hold: the store's own limit (`FILE_MAX_BYTES`).
pub(crate) const MAX: u64 = crate::workspace::attachments::FILE_MAX_BYTES;
const SAVED_SINCE_SLACK_MS: u64 = 2_000;

pub(crate) struct Opened {
    pub file: File,
    pub bytes: u64,
    pub name: String,
    /// The canonical path that was opened.
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refused {
    pub status: u16,
    pub message: String,
    pub code: Option<&'static str>,
}

impl Refused {
    pub(crate) fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            code: None,
        }
    }

    fn coded(status: u16, message: impl Into<String>, code: &'static str) -> Self {
        Self {
            code: Some(code),
            ..Self::new(status, message)
        }
    }

    fn outside() -> Self {
        Self::coded(
            403,
            "the linked file is outside this conversation's workspace",
            "outside_workspace",
        )
    }

    fn unavailable() -> Self {
        Self::new(404, "the linked file is unavailable")
    }
}

/// What a turn may send from besides its folders.
pub(crate) struct Places<'a> {
    pub roots: Vec<PathBuf>,
    pub data_dir: &'a Path,
    pub attachments: &'a Path,
    pub task_workspaces: PathBuf,
    pub bot: &'a str,
    pub thread: &'a str,
    /// Stored files of the conversation, by path and the name they were attached under.
    pub attached: Vec<(String, String)>,
    /// The person's own lines of the conversation, whose standalone tags also name stored files.
    pub texts: Vec<String>,
    /// When the turn started, in milliseconds.
    pub turn_started: Option<u64>,
}

enum Attempt {
    Refused(Refused),
    Skipped,
}

impl From<Refused> for Attempt {
    fn from(refused: Refused) -> Self {
        Self::Refused(refused)
    }
}

/// `open` of every folder down to `canonical` and of the file, none of them through a link.
fn open_beneath(canonical: &Path) -> Option<File> {
    let mut folder = File::from(rustix::fs::open("/", DIR, Mode::empty()).ok()?);
    let mut parts = canonical.components().filter_map(|part| match part {
        Component::Normal(name) => Some(name.to_owned()),
        _ => None,
    });
    let mut last = parts.next()?;
    for next in parts {
        folder = File::from(openat(&folder, &last, DIR, Mode::empty()).ok()?);
        last = next;
    }
    openat(
        &folder,
        &last,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()
    .map(File::from)
}

fn open_canonical(
    candidate: &Path,
    before: &Path,
    allowed: &dyn Fn(&Path) -> bool,
    max: u64,
) -> Result<Opened, Attempt> {
    if in_secret_folder_path(before) {
        return Err(Refused::coded(403, SECRET_WORDS, "secret_file").into());
    }
    let file = open_beneath(before).ok_or(Attempt::Skipped)?;
    let opened = file.metadata().map_err(|_| Attempt::Skipped)?;
    if opened.is_dir() {
        return Err(
            Refused::coded(400, "the link points to a folder, not a file", "directory").into(),
        );
    }
    if !opened.is_file() {
        return Err(Refused::new(400, "the link does not point to a regular file").into());
    }
    if opened.len() > max {
        return Err(Refused::coded(
            413,
            too_large_words(opened.len(), max, before),
            "file_too_large",
        )
        .into());
    }
    let after = std::fs::canonicalize(candidate).map_err(|_| Attempt::Skipped)?;
    if !allowed(&after) {
        return Err(Refused::outside().into());
    }
    if in_secret_folder_path(&after) {
        return Err(Refused::coded(403, SECRET_WORDS, "secret_file").into());
    }
    let now = std::fs::metadata(&after).map_err(|_| Attempt::Skipped)?;
    if opened.dev() != now.dev() || opened.ino() != now.ino() {
        return Err(Refused::new(409, "the linked file changed while it was being opened").into());
    }
    Ok(Opened {
        bytes: opened.len(),
        name: after
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        path: after.to_string_lossy().into_owned(),
        file,
    })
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

/// `openMessageFile`: a link or path read against `roots`, refused unless it ends inside one of them.
fn open_in_roots(requested: &str, roots: &[PathBuf], max: u64) -> Result<Opened, Refused> {
    let canonical: Vec<PathBuf> = roots
        .iter()
        .filter_map(|root| {
            std::fs::canonicalize(root)
                .ok()
                .filter(|real| real.is_dir())
        })
        .collect();
    if canonical.is_empty() {
        return Err(Refused::unavailable());
    }
    let wanted = Path::new(requested);
    let mut candidates: Vec<PathBuf> = if wanted.is_absolute() {
        vec![lexical(wanted)]
    } else {
        canonical
            .iter()
            .map(|root| lexical(&root.join(wanted)))
            .collect()
    };
    candidates.dedup();
    let mut saw_outside = false;
    for candidate in candidates {
        let Ok(before) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        let Some(root) = canonical.iter().find(|root| before.starts_with(root)) else {
            saw_outside = true;
            continue;
        };
        match open_canonical(&candidate, &before, &|after| after.starts_with(root), max) {
            Ok(opened) => return Ok(opened),
            Err(Attempt::Refused(refused)) => return Err(refused),
            Err(Attempt::Skipped) => {}
        }
    }
    Err(if saw_outside {
        Refused::outside()
    } else {
        Refused::unavailable()
    })
}

/// The link as the store spells it: a `file:` link as it is, a path with `%`, `?` and `#` escaped.
fn source_link(path: &str) -> String {
    if path.len() >= 5 && path[..5].eq_ignore_ascii_case("file:") {
        return path.to_owned();
    }
    let mut out = String::new();
    for character in path.chars() {
        match character {
            '%' | '?' | '#' => out.push_str(&format!("%{:02X}", character as u32)),
            other => out.push(other),
        }
    }
    out
}

fn file_url_path(path: &str) -> Option<String> {
    requested_path(path, true).ok()
}

/// A file saved in this turn at a place the person named: one copied file, never a folder or a link grant.
fn open_saved_since(href: &str, since: u64, data_dir: &Path, max: u64) -> Result<Opened, Refused> {
    let requested =
        requested_path(href, false).map_err(|(status, message)| Refused::new(status, message))?;
    if !requested.starts_with('/') || requested.starts_with("//") {
        return Err(Refused::outside());
    }
    let canonical = std::fs::canonicalize(&requested).map_err(|_| Refused::unavailable())?;
    let hidden = canonical.components().any(
        |part| matches!(part, Component::Normal(name) if name.as_encoded_bytes().starts_with(b".")),
    );
    let refused = std::fs::canonicalize(data_dir).ok();
    if hidden || refused.is_some_and(|root| canonical.starts_with(root)) {
        return Err(Refused::coded(
            403,
            "files in hidden folders or in the app's own data can't be attached",
            "outside_workspace",
        ));
    }
    let folder = canonical.parent().map(Path::to_owned).unwrap_or_default();
    let file = open_in_roots(&canonical.to_string_lossy(), &[folder], max)?;
    let modified =
        file.file.metadata().ok().and_then(|meta| {
            u64::try_from(meta.mtime() * 1000 + meta.mtime_nsec() / 1_000_000).ok()
        });
    if modified.is_none_or(|time| time + SAVED_SINCE_SLACK_MS < since) {
        return Err(Refused::coded(
            403,
            "that file is outside your working folder and was not saved during this turn, so it can't be attached",
            "outside_workspace",
        ));
    }
    Ok(file)
}

/// A stored file of this conversation, under the name it was attached with. Security: only a file directly in the attachment
/// store; a tag naming anything else on disk opens nothing.
fn open_attached(path: &str, places: &Places) -> Option<Opened> {
    let local = if path.len() >= 5 && path[..5].eq_ignore_ascii_case("file:") {
        file_url_path(path)?
    } else {
        path.to_owned()
    };
    let wanted = std::fs::canonicalize(&local).ok()?;
    let store = std::fs::canonicalize(places.attachments).ok()?;
    if wanted.parent()? != store {
        return None;
    }
    let name = places
        .attached
        .iter()
        .find_map(|(stored, name)| {
            (std::fs::canonicalize(stored).ok()? == wanted).then(|| name.clone())
        })
        .or_else(|| {
            places
                .texts
                .iter()
                .find_map(|text| user_tag_name(text, &local))
        })?;
    let mut file =
        open_in_roots(&wanted.to_string_lossy(), std::slice::from_ref(&store), MAX).ok()?;
    file.name = name;
    Some(file)
}

/// Where the first of these opens a file: the roots, then the inbox, then the conversation's stored files, then a file saved
/// this turn. Only the roots' own `outside_workspace` and not-found answers fall through, so a missing or oversized file in the
/// folder says exactly that.
pub(crate) fn open(path: &str, places: &Places) -> Result<Opened, Refused> {
    let href = source_link(path);
    let first = match requested_path(&href, true) {
        Ok(requested) => open_in_roots(&requested, &places.roots, MAX),
        Err((status, message)) => Err(Refused::new(status, message)),
    };
    let error = match first {
        Ok(opened) => return Ok(opened),
        Err(error) => error,
    };
    let outside = error.code == Some("outside_workspace");
    if outside || error.status == 404 {
        match inbox::open(
            &places.task_workspaces,
            (places.bot, places.thread),
            path,
            MAX,
        ) {
            Ok(Some(received)) => {
                return Ok(Opened {
                    bytes: received.bytes,
                    name: received.name,
                    path: received.path.to_string_lossy().into_owned(),
                    file: received.file,
                });
            }
            Ok(None) => {}
            Err(inbox::TooLarge(words)) => return Err(Refused::new(413, words)),
        }
        if let Some(stored) = open_attached(path, places) {
            return Ok(stored);
        }
    }
    if !outside {
        return Err(error);
    }
    match places.turn_started {
        Some(since) => open_saved_since(&href, since, places.data_dir, MAX),
        None => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Fixture {
        dir: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::Builder::new().prefix("omb").tempdir().unwrap();
            for folder in [
                "work",
                "elsewhere",
                "data/attachments",
                "data/task-workspaces/bot/thread",
            ] {
                std::fs::create_dir_all(dir.path().join(folder)).unwrap();
            }
            Self { dir }
        }

        fn path(&self, name: &str) -> PathBuf {
            std::fs::canonicalize(self.dir.path()).unwrap().join(name)
        }

        fn places(&self) -> Places<'static> {
            let data: &'static Path = Box::leak(self.path("data").into_boxed_path());
            let attachments: &'static Path =
                Box::leak(self.path("data/attachments").into_boxed_path());
            Places {
                roots: vec![self.path("work")],
                data_dir: data,
                attachments,
                task_workspaces: self.path("data/task-workspaces"),
                bot: "bot",
                thread: "thread",
                attached: vec![],
                texts: vec![],
                turn_started: None,
            }
        }
    }

    fn failure(result: Result<Opened, Refused>) -> (u16, String) {
        let refused = result.err().expect("refused");
        (refused.status, refused.message)
    }

    #[test]
    fn a_file_in_a_root_opens_relative_or_absolute_and_others_are_refused() {
        let f = Fixture::new();
        std::fs::write(f.path("work/a.txt"), "x").unwrap();
        std::fs::write(f.path("elsewhere/b.txt"), "x").unwrap();
        let places = f.places();
        assert_eq!(open("a.txt", &places).ok().unwrap().name, "a.txt");
        assert!(open(f.path("work/a.txt").to_str().unwrap(), &places).is_ok());
        assert_eq!(
            failure(open(f.path("elsewhere/b.txt").to_str().unwrap(), &places)).0,
            403
        );
        assert_eq!(failure(open("../elsewhere/b.txt", &places)).0, 403);
        assert_eq!(failure(open("missing.txt", &places)).0, 404);
        assert_eq!(failure(open("/etc/passwd", &places)).0, 403);
    }

    #[test]
    fn links_directories_and_devices_stay_out() {
        let f = Fixture::new();
        std::fs::write(f.path("elsewhere/b.txt"), "x").unwrap();
        symlink(f.path("elsewhere/b.txt"), f.path("work/link.txt")).unwrap();
        symlink(f.path("elsewhere"), f.path("work/dir")).unwrap();
        std::fs::create_dir_all(f.path("work/sub")).unwrap();
        std::fs::write(f.path("work/ok.txt"), "x").unwrap();
        symlink(f.path("work/ok.txt"), f.path("work/inside.txt")).unwrap();
        let places = f.places();
        assert_eq!(failure(open("link.txt", &places)).0, 403);
        assert_eq!(failure(open("dir/b.txt", &places)).0, 403);
        assert_eq!(
            failure(open("sub", &places)),
            (400, "the link points to a folder, not a file".to_owned())
        );
        assert!(
            open("inside.txt", &places).is_ok(),
            "a link that stays inside the folder is read as the file it leads to"
        );
        assert_eq!(failure(open("/dev/null", &places)).0, 403);
    }

    #[test]
    fn a_pipe_in_the_folder_is_not_a_regular_file_and_does_not_block() {
        let f = Fixture::new();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(f.path("work/pipe"))
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(
            failure(open("pipe", &f.places())),
            (400, "the link does not point to a regular file".to_owned())
        );
    }

    #[test]
    fn a_file_over_the_limit_and_a_secret_folder_are_refused_in_words() {
        let f = Fixture::new();
        std::fs::create_dir_all(f.path("work/.openmausbot-secrets")).unwrap();
        std::fs::write(f.path("work/.openmausbot-secrets/k.txt"), "x").unwrap();
        let places = f.places();
        let (status, message) = failure(open(".openmausbot-secrets/k.txt", &places));
        assert_eq!((status, message.as_str()), (403, SECRET_WORDS));
        let big = std::fs::File::create(f.path("work/big.bin")).unwrap();
        big.set_len(MAX + 1).unwrap();
        let (status, message) = failure(open("big.bin", &places));
        assert_eq!(status, 413);
        assert!(
            message.starts_with("This file is 100.1 MB, over the 100 MB limit"),
            "{message}"
        );
    }

    #[test]
    fn the_inbox_and_the_conversations_stored_files_open_from_outside_the_roots() {
        let f = Fixture::new();
        let mut copy = std::fs::File::create(f.path("stored.txt")).unwrap();
        std::io::Write::write_all(&mut copy, b"x").unwrap();
        let mut read = File::open(f.path("stored.txt")).unwrap();
        inbox::place(
            &f.path("data/task-workspaces/bot/thread"),
            ("walk", "asg"),
            false,
            &mut read,
            "got.txt",
        )
        .unwrap();
        std::fs::write(f.path("data/attachments/one.txt"), "x").unwrap();
        std::fs::write(f.path("data/attachments/two.txt"), "x").unwrap();
        let mut places = f.places();
        places.attached = vec![(
            f.path("data/attachments/one.txt")
                .to_string_lossy()
                .into_owned(),
            "Shown.txt".to_owned(),
        )];
        assert_eq!(
            open("inbox/walk/asg/got.txt", &places).ok().unwrap().name,
            "got.txt"
        );
        assert_eq!(
            open(
                f.path("data/attachments/one.txt").to_str().unwrap(),
                &places
            )
            .ok()
            .unwrap()
            .name,
            "Shown.txt"
        );
        assert_eq!(
            failure(open(
                f.path("data/attachments/two.txt").to_str().unwrap(),
                &places
            ))
            .0,
            403,
            "another conversation's stored file is out of reach"
        );
    }

    #[test]
    fn a_file_saved_this_turn_outside_the_folders_opens_only_when_fresh_and_not_hidden_or_in_the_data()
     {
        let f = Fixture::new();
        std::fs::write(f.path("elsewhere/new.txt"), "x").unwrap();
        std::fs::create_dir_all(f.path("elsewhere/.hidden")).unwrap();
        std::fs::write(f.path("elsewhere/.hidden/h.txt"), "x").unwrap();
        std::fs::write(f.path("data/inside.txt"), "x").unwrap();
        let now = u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap();
        let mut places = f.places();
        places.turn_started = Some(now - 1_000);
        assert!(open(f.path("elsewhere/new.txt").to_str().unwrap(), &places).is_ok());
        assert_eq!(
            failure(open(
                f.path("elsewhere/.hidden/h.txt").to_str().unwrap(),
                &places
            ))
            .0,
            403
        );
        assert_eq!(
            failure(open(f.path("data/inside.txt").to_str().unwrap(), &places)).0,
            403
        );
        places.turn_started = Some(now + 60_000);
        let (status, message) =
            failure(open(f.path("elsewhere/new.txt").to_str().unwrap(), &places));
        assert_eq!(status, 403);
        assert!(message.starts_with(
            "that file is outside your working folder and was not saved during this turn"
        ));
    }
}
