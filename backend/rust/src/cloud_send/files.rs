//! A move's bot files: the listing of each bot's folders by path, size and sha256, and one part of one file.

use crate::bot_move_files::{MAX_BOT_FILES, moved_file_path, walks_into};
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, openat, statat, unlinkat};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::FileExt;

const PARTIAL_MAX_AGE_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;
const SAFE_INTEGER: u64 = (1 << 53) - 1;

pub struct Listed {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

fn utf16_order(left: &str, right: &str) -> std::cmp::Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

/// The folder at this path, each folder on the way opened without following a link; None when one is missing or is a link.
fn open_folder(root: &File, relative: &str) -> io::Result<Option<File>> {
    let mut at = root.try_clone()?;
    for part in relative.split('/') {
        let opened = openat(
            &at,
            part,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        );
        at = match opened {
            Ok(next) => File::from(next),
            Err(rustix::io::Errno::NOENT | rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR) => {
                return Ok(None);
            }
            Err(error) => return Err(error.into()),
        };
    }
    Ok(Some(at))
}

fn names(root: &File, relative: &str) -> io::Result<Option<Vec<String>>> {
    let Some(dir) = open_folder(root, relative)? else {
        return Ok(None);
    };
    let mut names = Vec::new();
    for entry in Dir::new(dir.try_clone()?)? {
        let entry = entry?;
        if matches!(entry.file_name().to_bytes(), b"." | b"..") {
            continue;
        }
        if let Ok(name) = entry.file_name().to_str() {
            names.push(name.to_owned());
        }
    }
    names.sort_by(|left, right| utf16_order(left, right));
    Ok(Some(names))
}

pub(super) fn sha256_of(root: &File, path: &str) -> io::Result<String> {
    let mut file = File::from(openat(
        root,
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let mut hash = Sha256::new();
    let mut chunk = vec![0; 64 * 1024];
    loop {
        match file.read(&mut chunk)? {
            0 => break,
            read => hash.update(&chunk[..read]),
        }
    }
    Ok(hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn walk(root: &File, relative: &str, out: &mut Vec<Listed>) -> io::Result<()> {
    let Some(names) = names(root, relative)? else {
        return Ok(());
    };
    for name in names {
        if out.len() >= MAX_BOT_FILES {
            return Ok(());
        }
        if name == "node_modules" {
            continue;
        }
        let path = format!("{relative}/{name}");
        let Ok(stat) = statat(root, path.as_str(), AtFlags::SYMLINK_NOFOLLOW) else {
            continue;
        };
        match FileType::from_raw_mode(stat.st_mode) {
            FileType::Directory if walks_into(&path) => walk(root, &path, out)?,
            FileType::RegularFile if moved_file_path(&path) => {
                let sha256 = sha256_of(root, &path)?;
                out.push(Listed {
                    path,
                    size: u64::try_from(stat.st_size).map_err(io::Error::other)?,
                    sha256,
                });
            }
            _ => {}
        }
    }
    Ok(())
}

/// Every bot file of these bots, links never followed, folders in UTF-16 order as Node lists them.
pub fn list(root: &File, bots: &[&str]) -> io::Result<Vec<Listed>> {
    let mut out = Vec::new();
    for id in bots {
        if id.is_empty()
            || id.len() > 128
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            continue;
        }
        walk(root, &format!("workspaces/{id}"), &mut out)?;
        walk(root, &format!("task-workspaces/{id}"), &mut out)?;
    }
    Ok(out)
}

/// Up to `length` bytes of a bot file from `offset`; None when a part of its path is missing or a link.
pub fn read_part(
    root: &File,
    path: &str,
    offset: u64,
    length: usize,
) -> io::Result<Option<Vec<u8>>> {
    let mut at = String::new();
    for part in path.split('/') {
        if !at.is_empty() {
            at.push('/');
        }
        at.push_str(part);
        match statat(root, at.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) if FileType::from_raw_mode(stat.st_mode) != FileType::Symlink => {}
            _ => return Ok(None),
        }
    }
    let Ok(file) = openat(
        root,
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) else {
        return Ok(None);
    };
    let file = File::from(file);
    if !file.metadata()?.is_file() {
        return Ok(None);
    }
    let mut buffer = vec![0; length];
    let mut read = 0;
    while read < length {
        match file.read_at(
            &mut buffer[read..],
            offset
                .checked_add(read as u64)
                .ok_or(io::ErrorKind::InvalidInput)?,
        )? {
            0 => break,
            more => read += more,
        }
    }
    buffer.truncate(read);
    Ok(Some(buffer))
}

/// Removes the partial files of `tmp/move-files/` last written more than a day before `now_ms`, through no link.
pub fn tidy_partials(root: &File, now_ms: f64) {
    let open = |from: &File, name: &str| {
        openat(
            from,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
    };
    let Ok(tmp) = open(root, "tmp") else { return };
    let Ok(folder) = open(&File::from(tmp), "move-files") else {
        return;
    };
    let folder = File::from(folder);
    let Ok(listing) = Dir::new(folder.try_clone().expect("a held directory")) else {
        return;
    };
    for entry in listing.flatten() {
        let Ok(name) = entry.file_name().to_str() else {
            continue;
        };
        if !name.ends_with(".partial") {
            continue;
        }
        let Ok(stat) = statat(&folder, name, AtFlags::empty()) else {
            continue;
        };
        let modified = stat.st_mtime as f64 * 1000.0 + stat.st_mtime_nsec as f64 / 1e6;
        if now_ms - modified > PARTIAL_MAX_AGE_MS {
            let _ = unlinkat(&folder, name, AtFlags::empty());
        }
    }
}

/// Free and total bytes of the disk the data folder is on, each capped at the largest exact integer.
pub fn space(root: &File) -> Option<(u64, u64)> {
    let disk = rustix::fs::fstatvfs(root).ok()?;
    let unit = disk.f_frsize;
    let clamp = |blocks: u64| blocks.saturating_mul(unit).min(SAFE_INTEGER);
    Some((clamp(disk.f_bavail), clamp(disk.f_blocks)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn workspace() -> (tempfile::TempDir, File) {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::create_dir_all(dir.path().join("workspaces/bot")).expect("folder");
        let root = File::open(dir.path()).expect("root");
        (dir, root)
    }

    #[test]
    fn names_come_in_utf16_order_and_links_are_never_walked() {
        let (dir, root) = workspace();
        let bot = dir.path().join("workspaces/bot");
        std::fs::write(bot.join("\u{FF5E}.txt"), "a").unwrap();
        std::fs::write(bot.join("\u{1F600}.txt"), "b").unwrap();
        std::fs::write(bot.join("plain.txt"), "").unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "secret").unwrap();
        symlink(outside.path().join("secret.txt"), bot.join("link.txt")).unwrap();
        symlink(outside.path(), bot.join("folder")).unwrap();
        let listed = list(&root, &["bot", "../bot", ""]).unwrap();
        let paths: Vec<_> = listed.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "workspaces/bot/plain.txt",
                "workspaces/bot/\u{1F600}.txt",
                "workspaces/bot/\u{FF5E}.txt"
            ]
        );
        assert_eq!(
            listed[0].sha256,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn a_part_is_read_through_no_link() {
        let (dir, root) = workspace();
        let bot = dir.path().join("workspaces/bot");
        std::fs::write(bot.join("a.txt"), "hello").unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "secret").unwrap();
        symlink(outside.path().join("secret.txt"), bot.join("link.txt")).unwrap();
        symlink(outside.path(), dir.path().join("workspaces/other")).unwrap();
        assert_eq!(
            read_part(&root, "workspaces/bot/a.txt", 1, 3)
                .unwrap()
                .as_deref(),
            Some(&b"ell"[..])
        );
        assert_eq!(
            read_part(&root, "workspaces/bot/a.txt", 9, 3)
                .unwrap()
                .as_deref(),
            Some(&b""[..])
        );
        let made = std::process::Command::new("mkfifo")
            .arg(bot.join("pipe"))
            .status()
            .unwrap();
        assert!(made.success());
        for refused in [
            "workspaces/bot/pipe",
            "workspaces/bot/link.txt",
            "workspaces/other/secret.txt",
            "workspaces/bot/missing",
            "workspaces/bot",
        ] {
            assert!(
                read_part(&root, refused, 0, 10).unwrap().is_none(),
                "{refused}"
            );
        }
    }

    #[test]
    fn only_old_partial_files_go_and_never_through_a_link() {
        let (dir, root) = workspace();
        let folder = dir.path().join("tmp/move-files");
        std::fs::create_dir_all(&folder).unwrap();
        for name in ["old.partial", "new.partial", "old.other"] {
            std::fs::write(folder.join(name), "x").unwrap();
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
            * 1000.0;
        tidy_partials(&root, now + 2.0 * 24.0 * 3600.0 * 1000.0);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        let far = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(far.path().join("move-files")).unwrap();
        std::fs::write(far.path().join("move-files/far.partial"), "x").unwrap();
        std::fs::remove_dir_all(dir.path().join("tmp")).unwrap();
        symlink(far.path(), dir.path().join("tmp")).unwrap();
        tidy_partials(&root, now + 2.0 * 24.0 * 3600.0 * 1000.0);
        assert!(far.path().join("move-files/far.partial").exists());
    }
}
