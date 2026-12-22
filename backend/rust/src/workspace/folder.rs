#[cfg(any(test, feature = "contract-fixture"))]
use rustix::fs::open;
use rustix::fs::{AtFlags, Mode, OFlags, fchmod, fsync, mkdirat, openat, renameat, unlinkat};
use rustix::io::Errno;
#[cfg(any(test, feature = "contract-fixture"))]
use std::path::{Component, Path, PathBuf};
use std::{
    fs::File,
    io::{self, Read, Write},
};

pub(in crate::workspace) const DIR: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

#[cfg(any(test, feature = "contract-fixture"))]
pub(in crate::workspace) enum SelectionError {
    Relative,
    Missing,
    NotDirectory,
    Unavailable,
}

#[cfg(any(test, feature = "contract-fixture"))]
pub(in crate::workspace) fn selected_dir(
    selected: &Path,
) -> Result<(File, PathBuf), SelectionError> {
    if !selected.is_absolute() {
        return Err(SelectionError::Relative);
    }
    let canonical = selected
        .canonicalize()
        .map_err(|_| SelectionError::Missing)?;
    if canonical.to_str().is_none() {
        return Err(SelectionError::Missing);
    }
    if canonical
        .metadata()
        .is_ok_and(|metadata| !metadata.is_dir())
    {
        return Err(SelectionError::NotDirectory);
    }
    let mut dir =
        File::from(open("/", DIR, Mode::empty()).map_err(|_| SelectionError::Unavailable)?);
    for part in canonical.components() {
        if let Component::Normal(name) = part {
            dir = File::from(
                openat(&dir, name, DIR, Mode::empty()).map_err(|_| SelectionError::Missing)?,
            );
        }
    }
    Ok((dir, canonical))
}

pub(in crate::workspace) fn ensure_private_dir(dir: &File, name: &str) -> io::Result<File> {
    match mkdirat(dir, name, Mode::RUSR | Mode::WUSR | Mode::XUSR) {
        Ok(()) => fsync(dir)?,
        Err(Errno::EXIST) => (),
        Err(error) => return Err(error.into()),
    }
    Ok(File::from(openat(dir, name, DIR, Mode::empty())?))
}

pub(in crate::workspace) fn read(
    dir: &File,
    name: impl rustix::path::Arg,
    limit: usize,
) -> io::Result<Vec<u8>> {
    let file = File::from(openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    read_file(file, limit)
}

pub(super) fn read_file(file: File, limit: usize) -> io::Result<Vec<u8>> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if metadata.len() > limit as u64 {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

pub(in crate::workspace) fn write_private_atomic(
    dir: &File,
    name: &str,
    staging_prefix: &str,
    bytes: &[u8],
) -> io::Result<()> {
    let temp = format!("{staging_prefix}{}", uuid::Uuid::new_v4());
    let mode = Mode::RUSR | Mode::WUSR;
    let mut file = File::from(openat(
        dir,
        temp.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
        mode,
    )?);
    let saved = (|| {
        fchmod(&file, mode)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        renameat(dir, temp.as_str(), dir, name)?;
        Ok(())
    })();
    if saved.is_err() {
        let _ = unlinkat(dir, temp.as_str(), AtFlags::empty());
    }
    saved
}

pub(in crate::workspace) fn remove(dir: &File, name: &str) -> io::Result<()> {
    match unlinkat(dir, name, AtFlags::empty()) {
        Ok(()) => Ok(()),
        Err(Errno::NOENT) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn selection_matrix_matches_the_picker_rules() {
        assert!(matches!(
            selected_dir(Path::new("relative")),
            Err(SelectionError::Relative)
        ));
        assert!(matches!(
            selected_dir(Path::new("/nonexistent/omb-folder")),
            Err(SelectionError::Missing)
        ));

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("plain.txt");
        fs::write(&file, "x").unwrap();
        assert!(matches!(
            selected_dir(&file),
            Err(SelectionError::NotDirectory)
        ));

        let (opened, canonical) = selected_dir(dir.path()).ok().unwrap();
        assert_eq!(canonical, dir.path().canonicalize().unwrap());
        fs::write(dir.path().join("note.txt"), "hello").unwrap();
        assert_eq!(read(&opened, "note.txt", 16).unwrap(), b"hello");
    }

    #[test]
    fn read_guards_reject_non_files_symlinks_and_overflow() {
        let dir = tempfile::tempdir().unwrap();
        let (opened, _) = selected_dir(dir.path()).ok().unwrap();

        assert!(read(&opened, "missing.txt", 16).is_err());
        fs::create_dir(dir.path().join("sub")).unwrap();
        let nested = read(&opened, "sub", 16);
        assert!(matches!(nested, Err(error) if error.kind() == io::ErrorKind::InvalidData));

        fs::write(dir.path().join("target.txt"), "hello").unwrap();
        std::os::unix::fs::symlink(dir.path().join("target.txt"), dir.path().join("link.txt"))
            .unwrap();
        assert!(read(&opened, "link.txt", 16).is_err());

        assert!(matches!(
            read(&opened, "target.txt", 4),
            Err(error) if error.kind() == io::ErrorKind::FileTooLarge
        ));
        assert_eq!(read(&opened, "target.txt", 5).unwrap(), b"hello");

        let fifo = dir.path().join("pipe");
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .output()
            .unwrap();
        let piped = read(&opened, "pipe", 16);
        assert!(matches!(piped, Err(error) if error.kind() == io::ErrorKind::InvalidData));
    }
}
