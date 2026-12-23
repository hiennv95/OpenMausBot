//! `POST /api/cloud-send/files`: one part of a bot file, kept as a partial file until the whole file has arrived and its
//! hash is right, then linked into place. A file already there is never written over; it is a conflict.

use super::files::sha256_of;
use crate::bot_move_files::moved_file_path;
use rustix::fs::{
    AtFlags, FileType, Mode, OFlags, linkat, mkdirat, openat, renameat, statat, unlinkat,
};
use rustix::io::Errno;
use serde_json::{Value, json};
use std::fs::File;
use std::io::{self, Write};
use std::sync::Mutex;

/// A part of a file, well under My Cloud's request limits.
pub const PART_BYTES: usize = 8 * 1024 * 1024;
const SET_ASIDE: &str = "move-back-kept";
const DIR: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// One writer at a time to the partial files and the places they are linked to.
static WRITING: Mutex<()> = Mutex::new(());

pub struct Put {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub offset: u64,
    pub replace: bool,
    pub expect: Option<String>,
}

pub struct Answer {
    pub status: u16,
    pub body: Value,
}

fn answer(status: u16, body: Value) -> io::Result<Answer> {
    Ok(Answer { status, body })
}

fn conflict() -> io::Result<Answer> {
    answer(409, json!({"conflict": true}))
}

fn partial_name(put: &Put) -> String {
    format!("{}-{}.partial", put.sha256, put.size)
}

/// The data folder's `tmp/move-files`, made when missing.
fn staging(root: &File) -> io::Result<File> {
    let mut at = root.try_clone()?;
    for name in ["tmp", "move-files"] {
        match mkdirat(&at, name, Mode::RWXU) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(error) => return Err(error.into()),
        }
        at = File::from(openat(&at, name, DIR, Mode::empty())?);
    }
    Ok(at)
}

/// Each folder of `path` from the data folder down, made when missing; None when one is a link or not a folder.
fn real_folders(root: &File, path: &str) -> io::Result<Option<File>> {
    let mut at = root.try_clone()?;
    for name in path.split('/').filter(|name| !name.is_empty()) {
        let opened = match openat(&at, name, DIR, Mode::empty()) {
            Err(Errno::NOENT) => {
                match mkdirat(&at, name, Mode::RWXU) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(error) => return Err(error.into()),
                }
                openat(&at, name, DIR, Mode::empty())
            }
            other => other,
        };
        at = match opened {
            Ok(next) => File::from(next),
            Err(Errno::LOOP | Errno::NOTDIR) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
    }
    Ok(Some(at))
}

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn kind(dir: &File, name: &str) -> io::Result<Option<FileType>> {
    match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(FileType::from_raw_mode(stat.st_mode))),
        Err(Errno::NOENT) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn hash_in(dir: &File, name: &str) -> Option<String> {
    sha256_of(dir, name).ok()
}

/// The bytes of this file's partial file, 0 when there is none.
pub fn held(root: &File, put: &Put) -> io::Result<u64> {
    let folder = staging(root)?;
    match statat(&folder, partial_name(put).as_str(), AtFlags::empty()) {
        Ok(stat) => Ok(u64::try_from(stat.st_size).unwrap_or(0)),
        Err(Errno::NOENT) => Ok(0),
        Err(error) => Err(error.into()),
    }
}

/// What the first checks say before any byte is taken: an answer, or the partial's size to continue from.
pub enum Start {
    Answer(Answer),
    Take(u64),
}

/// The bot a bot file path belongs to.
pub fn bot_of(path: &str) -> Option<&str> {
    let (id, rest) = path
        .strip_prefix("workspaces/")
        .or_else(|| path.strip_prefix("task-workspaces/"))?
        .split_once('/')?;
    let valid = (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    (valid && !rest.is_empty() && moved_file_path(path)).then_some(id)
}

pub fn start(root: &File, put: &Put, bot_here: bool) -> io::Result<Start> {
    if bot_of(&put.path).is_none() {
        return Ok(Start::Answer(Answer {
            status: 400,
            body: json!({"error": "not a bot file a move carries"}),
        }));
    }
    if !bot_here {
        return Ok(Start::Answer(Answer {
            status: 409,
            body: json!({"error": "This file's bot is not on My Cloud yet."}),
        }));
    }
    let held = held(root, put)?;
    Ok(if put.offset == held {
        Start::Take(held)
    } else {
        Start::Answer(Answer {
            status: 409,
            body: json!({"received": held}),
        })
    })
}

/// The most bytes this part may hold.
pub fn limit(put: &Put, held: u64) -> Option<usize> {
    let left = put.size.checked_sub(held)?;
    Some(usize::try_from(left).unwrap_or(usize::MAX).min(PART_BYTES))
}

pub fn too_long(held: u64) -> Answer {
    Answer {
        status: 413,
        body: json!({"error": "the part runs past the file's size", "received": held}),
    }
}

/// Adds the part and, when the file is whole, puts it in place.
pub fn take(
    root: &File,
    put: &Put,
    bytes: &[u8],
    held_before: u64,
    returning: Option<(&str, &str)>,
) -> io::Result<Answer> {
    let _writing = WRITING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let folder = staging(root)?;
    let name = partial_name(put);
    if held(root, put)? != held_before {
        return answer(409, json!({"received": held(root, put)?}));
    }
    if !bytes.is_empty() || put.size == 0 {
        let mut file = File::from(openat(
            &folder,
            name.as_str(),
            OFlags::WRONLY
                | OFlags::APPEND
                | OFlags::CREATE
                | OFlags::NOFOLLOW
                | OFlags::NONBLOCK
                | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        if !file.metadata()?.is_file() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        file.write_all(bytes)?;
    }
    let received = held_before + bytes.len() as u64;
    if received < put.size {
        return answer(200, json!({"received": received}));
    }
    if hash_in(&folder, &name).as_deref() != Some(put.sha256.as_str()) {
        let _ = unlinkat(&folder, name.as_str(), AtFlags::empty());
        return answer(
            422,
            json!({"error": "the file arrived different from what was sent"}),
        );
    }
    place(root, &folder, put, &name, returning)
}

fn place(
    root: &File,
    folder: &File,
    put: &Put,
    name: &str,
    returning: Option<(&str, &str)>,
) -> io::Result<Answer> {
    let (parent, leaf) = split(&put.path);
    let Some(dir) = real_folders(root, parent)? else {
        return conflict();
    };
    let drop_partial = || {
        let _ = unlinkat(folder, name, AtFlags::empty());
    };
    let there = kind(&dir, leaf)?;
    if there.is_some_and(|kind| kind != FileType::RegularFile) {
        return conflict();
    }
    if there.is_some() && hash_in(&dir, leaf).as_deref() == Some(put.sha256.as_str()) {
        drop_partial();
        return answer(201, json!({"stored": false}));
    }
    if there.is_some()
        && let Some((bot, at)) = returning
        && set_aside(root, &dir, parent, leaf, &format!("{bot}-{at}"))?
    {
        linkat(folder, name, &dir, leaf, AtFlags::empty())?;
        drop_partial();
        return answer(201, json!({"stored": true, "setAside": true}));
    }
    if put.replace
        && there.is_some()
        && let Some(expect) = &put.expect
        && hash_in(&dir, leaf).as_deref() == Some(expect.as_str())
    {
        let placed = format!("{}.placing", uuid::Uuid::new_v4());
        linkat(folder, name, folder, placed.as_str(), AtFlags::empty())?;
        renameat(folder, placed.as_str(), &dir, leaf)?;
        drop_partial();
        return answer(201, json!({"stored": true}));
    }
    if there.is_some() {
        return conflict();
    }
    match linkat(folder, name, &dir, leaf, AtFlags::empty()) {
        Ok(()) => {}
        Err(Errno::EXIST) => return conflict(),
        Err(error) => return Err(error.into()),
    }
    drop_partial();
    answer(201, json!({"stored": true}))
}

/// The file here moved to `move-back-kept/<hold>/<path>`; false when that could not be done or something is there.
fn set_aside(root: &File, dir: &File, parent: &str, leaf: &str, hold: &str) -> io::Result<bool> {
    let aside = format!("{SET_ASIDE}/{hold}/{parent}");
    let Some(into) = real_folders(root, &aside)? else {
        return Ok(false);
    };
    if kind(&into, leaf)?.is_some() {
        return Ok(false);
    }
    Ok(renameat(dir, leaf, &into, leaf).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::symlink;

    fn put(path: &str, bytes: &[u8]) -> Put {
        Put {
            path: path.into(),
            size: bytes.len() as u64,
            sha256: Sha256::digest(bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
            offset: 0,
            replace: false,
            expect: None,
        }
    }

    fn send(root: &File, put: &Put, bytes: &[u8], returning: Option<(&str, &str)>) -> Answer {
        match start(root, put, true).unwrap() {
            Start::Take(held) => take(root, put, bytes, held, returning).unwrap(),
            Start::Answer(done) => done,
        }
    }

    #[test]
    fn a_file_comes_in_parts_and_lands_whole_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let root = File::open(dir.path()).unwrap();
        let mut whole = put("workspaces/b1/a/b.txt", b"hello world");
        let first = send(&root, &whole, b"hello", None);
        assert_eq!((first.status, first.body), (200, json!({"received": 5})));
        assert!(!dir.path().join("workspaces/b1/a/b.txt").exists());
        whole.offset = 5;
        let last = send(&root, &whole, b" world", None);
        assert_eq!((last.status, last.body), (201, json!({"stored": true})));
        assert_eq!(
            std::fs::read(dir.path().join("workspaces/b1/a/b.txt")).unwrap(),
            b"hello world"
        );
        let left: Vec<_> = std::fs::read_dir(dir.path().join("tmp/move-files"))
            .unwrap()
            .collect();
        assert!(left.is_empty());
    }

    #[test]
    fn a_wrong_hash_removes_the_partial_and_a_wrong_offset_says_where_to_go_on() {
        let dir = tempfile::tempdir().unwrap();
        let root = File::open(dir.path()).unwrap();
        let mut lying = put("workspaces/b1/x", b"abc");
        lying.sha256 = "0".repeat(64);
        let bad = send(&root, &lying, b"abc", None);
        assert_eq!(bad.status, 422);
        assert!(!dir.path().join("workspaces/b1/x").exists());
        let part = put("workspaces/b1/y", b"abcdef");
        send(&root, &part, b"abc", None);
        let mut skipped = put("workspaces/b1/y", b"abcdef");
        skipped.offset = 1;
        assert!(
            matches!(start(&root, &skipped, true).unwrap(), Start::Answer(a) if a.status == 409 && a.body == json!({"received": 3}))
        );
    }

    #[test]
    fn a_file_that_is_there_is_never_written_over_unless_it_is_the_one_expected() {
        let dir = tempfile::tempdir().unwrap();
        let root = File::open(dir.path()).unwrap();
        std::fs::create_dir_all(dir.path().join("workspaces/b1")).unwrap();
        std::fs::write(dir.path().join("workspaces/b1/f"), "old").unwrap();
        let mut news = put("workspaces/b1/f", b"new");
        assert_eq!(send(&root, &news, b"new", None).status, 409);
        assert_eq!(
            std::fs::read(dir.path().join("workspaces/b1/f")).unwrap(),
            b"old"
        );
        news.offset = 3;
        news.replace = true;
        news.expect = Some("1".repeat(64));
        assert_eq!(send(&root, &news, b"", None).status, 409);
        news.expect = Some(put("f", b"old").sha256);
        assert_eq!(send(&root, &news, b"", None).body, json!({"stored": true}));
        assert_eq!(
            std::fs::read(dir.path().join("workspaces/b1/f")).unwrap(),
            b"new"
        );
        news.offset = 0;
        let same = send(&root, &news, b"new", None);
        assert_eq!(same.body, json!({"stored": false}));
    }

    #[test]
    fn a_bot_coming_back_sets_its_old_file_aside() {
        let dir = tempfile::tempdir().unwrap();
        let root = File::open(dir.path()).unwrap();
        std::fs::create_dir_all(dir.path().join("workspaces/b1")).unwrap();
        std::fs::write(dir.path().join("workspaces/b1/f"), "old").unwrap();
        let news = put("workspaces/b1/f", b"new");
        let done = send(&root, &news, b"new", Some(("b1", "77")));
        assert_eq!(done.body, json!({"stored": true, "setAside": true}));
        assert_eq!(
            std::fs::read(dir.path().join("move-back-kept/b1-77/workspaces/b1/f")).unwrap(),
            b"old"
        );
        assert_eq!(
            std::fs::read(dir.path().join("workspaces/b1/f")).unwrap(),
            b"new"
        );
    }

    #[test]
    fn nothing_is_written_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = File::open(dir.path()).unwrap();
        std::fs::create_dir_all(dir.path().join("workspaces")).unwrap();
        symlink(outside.path(), dir.path().join("workspaces/b1")).unwrap();
        let through = put("workspaces/b1/f", b"x");
        assert_eq!(send(&root, &through, b"x", None).status, 409);
        assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
        std::fs::create_dir_all(dir.path().join("workspaces/b2")).unwrap();
        symlink(
            outside.path().join("target"),
            dir.path().join("workspaces/b2/f"),
        )
        .unwrap();
        let onto = put("workspaces/b2/f", b"x");
        assert_eq!(send(&root, &onto, b"x", None).status, 409);
        assert!(!outside.path().join("target").exists());
    }

    #[test]
    fn a_partial_that_is_a_link_is_never_followed() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = File::open(dir.path()).unwrap();
        let put = put("workspaces/b1/f", b"abc");
        std::fs::create_dir_all(dir.path().join("tmp/move-files")).unwrap();
        symlink(
            outside.path().join("sink"),
            dir.path().join("tmp/move-files").join(partial_name(&put)),
        )
        .unwrap();
        assert!(take(&root, &put, b"abc", 0, None).is_err());
        assert!(!outside.path().join("sink").exists());
    }

    #[test]
    fn what_is_not_a_bot_file_or_has_no_bot_is_refused_before_a_byte_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let root = File::open(dir.path()).unwrap();
        for path in [
            "config.json",
            "workspaces/b1",
            "workspaces/b1/../x",
            "workspaces/b1/memory/m.md",
            "workspaces/b1/node_modules/x",
        ] {
            assert!(
                matches!(start(&root, &put(path, b"x"), true).unwrap(), Start::Answer(a) if a.status == 400),
                "{path}"
            );
        }
        assert!(
            matches!(start(&root, &put("workspaces/b1/f", b"x"), false).unwrap(), Start::Answer(a) if a.status == 409)
        );
        assert_eq!(limit(&put("workspaces/b1/f", b"abc"), 4), None);
    }
}
