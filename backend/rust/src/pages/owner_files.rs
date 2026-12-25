//! An owner-only page's files, kept in the data folder under `owner-pages/<page id>/` and served only behind the owner's
//! sign-in (pinned Node server/pages/owner-files.ts). Only paths a page may carry are read back, and never through a
//! link at the last step.
use super::page_file_path;
use std::path::{Path, PathBuf};

pub const DIR: &str = "owner-pages";
pub const FILE_MAX: u64 = 64 * 1024 * 1024;

pub struct OwnerFiles {
    dir: PathBuf,
}

impl OwnerFiles {
    pub fn new(data: &Path) -> Self {
        Self {
            dir: data.join(DIR),
        }
    }

    fn folder(&self, page: &str) -> Option<PathBuf> {
        super::page_id(page).then(|| self.dir.join(page))
    }

    /// A save that stopped between its two renames left the complete page under the backup name.
    fn restore(&self, target: &Path) {
        let backup = PathBuf::from(format!("{}.old", target.display()));
        if !target.exists() && backup.exists() {
            let _ = std::fs::rename(&backup, target);
        }
    }

    /// The bytes of one file of the page, or None for a path the page cannot hold, a link, a folder, or a missing file.
    pub fn read(&self, page: &str, path: &str) -> Option<Vec<u8>> {
        let file = page_file_path(path)?;
        let target = self.folder(page)?;
        self.restore(&target);
        let full = target.join(&file);
        let metadata = std::fs::symlink_metadata(&full).ok()?;
        if !metadata.is_file() || metadata.len() > FILE_MAX {
            return None;
        }
        std::fs::read(full).ok()
    }

    pub fn has(&self, page: &str) -> bool {
        let Some(target) = self.folder(page) else {
            return false;
        };
        self.restore(&target);
        std::fs::symlink_metadata(target.join("index.html"))
            .is_ok_and(|metadata| metadata.is_file())
    }

    pub fn remove(&self, page: &str) -> std::io::Result<()> {
        let Some(target) = self.folder(page) else {
            return Ok(());
        };
        for path in [PathBuf::from(format!("{}.old", target.display())), target] {
            match std::fs::remove_dir_all(&path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "abcdefghij0123456789";

    #[test]
    fn a_page_reads_its_own_files_only_and_never_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let page = dir.path().join(DIR).join(ID);
        std::fs::create_dir_all(page.join("a")).unwrap();
        std::fs::write(page.join("index.html"), "<p>hi</p>").unwrap();
        std::fs::write(page.join("a/b c.css"), "x").unwrap();
        std::fs::write(dir.path().join("secret"), "s").unwrap();
        std::os::unix::fs::symlink(dir.path().join("secret"), page.join("link.txt")).unwrap();
        let files = OwnerFiles::new(dir.path());
        assert!(files.has(ID));
        assert_eq!(files.read(ID, "").as_deref(), Some(&b"<p>hi</p>"[..]));
        assert_eq!(files.read(ID, "a/b%20c.css").as_deref(), Some(&b"x"[..]));
        assert_eq!(files.read(ID, "link.txt"), None);
        assert_eq!(files.read(ID, "../secret"), None);
        assert_eq!(files.read(ID, "a"), None);
        files.remove(ID).unwrap();
        assert!(!files.has(ID));
    }

    #[test]
    fn a_save_cut_off_between_its_renames_is_put_back_on_the_next_read() {
        let dir = tempfile::tempdir().unwrap();
        let backup = dir.path().join(DIR).join(format!("{ID}.old"));
        std::fs::create_dir_all(&backup).unwrap();
        std::fs::write(backup.join("index.html"), "old").unwrap();
        let files = OwnerFiles::new(dir.path());
        assert_eq!(files.read(ID, "index.html").as_deref(), Some(&b"old"[..]));
        assert!(!backup.exists());
    }
}
