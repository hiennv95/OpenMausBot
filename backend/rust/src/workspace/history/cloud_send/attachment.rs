//! Stored attachments as a move reads them: only a regular file directly inside the attachments folder, never through a link.

use axum::body::{Body, Bytes};
use futures_util::stream;
use rustix::fs::{Mode, OFlags, open};
use std::convert::Infallible;
use std::fs::{self, File, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use tokio::io::AsyncReadExt;

const CHUNK: usize = 64 * 1024;

fn same(left: &Metadata, right: &Metadata) -> bool {
    (
        left.dev(),
        left.ino(),
        left.size(),
        left.mtime(),
        left.mtime_nsec(),
        left.ctime(),
        left.ctime_nsec(),
    ) == (
        right.dev(),
        right.ino(),
        right.size(),
        right.mtime(),
        right.mtime_nsec(),
        right.ctime(),
        right.ctime_nsec(),
    )
}

/// The file, opened, and its size; None when `name` is not a regular file whose real folder is the attachments folder's.
pub(super) fn open_contained(folder: &Path, name: &str) -> Option<(File, u64)> {
    if name.is_empty() || matches!(name, "." | "..") || name.contains(['/', '\\']) {
        return None;
    }
    let path = folder.join(name);
    let entry = fs::symlink_metadata(&path).ok().filter(Metadata::is_file)?;
    if fs::canonicalize(&path).ok()?.parent()? != fs::canonicalize(folder).ok()? {
        return None;
    }
    let file = File::from(
        open(
            &path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .ok()?,
    );
    let opened = file.metadata().ok()?;
    (opened.is_file() && same(&opened, &entry)).then_some((file, entry.len()))
}

pub(super) fn held(folder: &Path, name: &str) -> bool {
    open_contained(folder, name).is_some()
}

/// The size of a regular file of that name; links are never followed.
pub(super) fn size_of(folder: &Path, name: &str) -> Option<u64> {
    fs::symlink_metadata(folder.join(name))
        .ok()
        .filter(Metadata::is_file)
        .map(|entry| entry.len())
}

/// The first `size` bytes of the file, a chunk at a time.
pub(super) fn body(file: File, size: u64) -> Body {
    let file = tokio::fs::File::from_std(file);
    Body::from_stream(stream::unfold(
        (file, size),
        |(mut file, left)| async move {
            if left == 0 {
                return None;
            }
            let mut chunk =
                Vec::with_capacity(usize::try_from(left).map_or(CHUNK, |left| left.min(CHUNK)));
            match (&mut file).take(left).read_buf(&mut chunk).await {
                Ok(0) | Err(_) => None,
                Ok(read) => Some((
                    Ok::<_, Infallible>(Bytes::from(chunk)),
                    (file, left - read as u64),
                )),
            }
        },
    ))
}
