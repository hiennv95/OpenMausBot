//! File helpers the skill stores share: entries checked without following links, as pinned Node's `skill-storage.ts`.

use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EntryState {
    Missing,
    Directory,
    Unsafe,
}

/// `directoryEntryState`: a real folder, nothing there, or anything else (a link, a file).
pub fn directory_state(path: &Path) -> EntryState {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => EntryState::Directory,
        Ok(_) => EntryState::Unsafe,
        Err(_) => EntryState::Missing,
    }
}

pub fn entry_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// `readFileNoFollow`: a plain file opened without following a link, at most `max` bytes.
pub fn read_no_follow(path: &Path, max: Option<u64>) -> Option<Vec<u8>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        rustix::fs::OFlags::NOFOLLOW.bits() as i32,
    );
    let file = options.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || max.is_some_and(|max| meta.len() > max) {
        return None;
    }
    let mut bytes = Vec::new();
    match max {
        Some(max) => {
            file.take(max + 1).read_to_end(&mut bytes).ok()?;
            (bytes.len() as u64 <= max).then_some(bytes)
        }
        None => {
            let mut file = file;
            file.read_to_end(&mut bytes).ok()?;
            Some(bytes)
        }
    }
}

pub fn read_text_no_follow(path: &Path, max: Option<u64>) -> Option<String> {
    read_no_follow(path, max).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

pub fn read_json(path: &Path) -> Option<Value> {
    crate::json_input::from_slice(&fs::read(path).ok()?).ok()
}

fn private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)
    }
}

/// `writeFileAtomic(path, JSON.stringify(value, null, 2) + "\n", { mode: 0o600 })`, its folder made private first.
pub fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    private_dir(path.parent().unwrap_or(Path::new(".")))?;
    let text = format!(
        "{}\n",
        serde_json::to_string_pretty(value).map_err(io::Error::other)?
    );
    crate::memory::store::write_atomic(path, &text)
}

pub fn make_private_dir(path: &Path) -> io::Result<()> {
    private_dir(path)
}

/// `path.resolve` of an absolute path: `.` and `..` folded without reading the disk.
pub fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// `resolveThroughLinks`: the real path of the deepest part that exists, the rest appended.
pub fn resolve_through_links(path: &Path) -> PathBuf {
    let start = lexical(path);
    let mut missing = Vec::new();
    let mut current = start.clone();
    loop {
        if let Ok(real) = fs::canonicalize(&current) {
            let mut out = real;
            for part in missing.iter().rev() {
                out.push(part);
            }
            return out;
        }
        let Some(parent) = current.parent().map(Path::to_path_buf) else {
            return start;
        };
        if parent == current {
            return start;
        }
        if let Some(name) = current.file_name() {
            missing.push(name.to_owned());
        }
        current = parent;
    }
}

/// `isInside`: `child` is `parent` or below it, by path alone.
pub fn is_inside(child: &Path, parent: &Path) -> bool {
    lexical(child).starts_with(lexical(parent))
}
