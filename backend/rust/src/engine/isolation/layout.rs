use super::policy::{BotId, BotPolicy};
use rustix::fd::OwnedFd;
use rustix::fs::{Mode, OFlags};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// One bot's private HOME, temp, config and session directories under its policy's state root, each 0700 and owned
/// by the backend's user. Security invariant: they never point at the real user's HOME or shared engine folders,
/// because the state root was checked against [`super::policy::Protected`].
#[derive(Clone, Debug)]
pub struct BotLayout {
    bot: BotId,
    root: PathBuf,
    home: PathBuf,
    temp: PathBuf,
    config: PathBuf,
    session: PathBuf,
}

impl BotLayout {
    /// Creates any missing directory and tightens existing ones to 0700. A symlink, a non-directory or a directory
    /// owned by another user at any of these paths is refused.
    pub fn prepare(policy: &BotPolicy) -> io::Result<Self> {
        let root = policy.state_root().to_path_buf();
        let layout = Self {
            bot: policy.id().clone(),
            home: root.join("home"),
            temp: root.join("tmp"),
            config: root.join("config"),
            session: root.join("session"),
            root,
        };
        let parent = layout
            .root
            .parent()
            .ok_or_else(|| refused(&layout.root, "has no parent"))?;
        let name = layout
            .root
            .file_name()
            .ok_or_else(|| refused(&layout.root, "has no name"))?;
        let parent = rustix::fs::open(
            parent,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let root = private_dir_at(&parent, Path::new(name), &layout.root)?;
        for (dir, name) in [
            (&layout.home, "home"),
            (&layout.temp, "tmp"),
            (&layout.config, "config"),
            (&layout.session, "session"),
        ] {
            private_dir_at(&root, Path::new(name), dir)?;
        }
        layout.verify()?;
        Ok(layout)
    }

    /// Checks every directory is still a real 0700 directory owned by the backend's user, with no symlinked ancestor.
    pub fn verify(&self) -> io::Result<()> {
        let owner = rustix::process::geteuid().as_raw();
        for dir in self.dirs() {
            let metadata = dir.symlink_metadata()?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(refused(dir, "is not a directory"));
            }
            if metadata.uid() != owner {
                return Err(refused(dir, "is owned by another user"));
            }
            if metadata.mode() & 0o7777 != 0o700 {
                return Err(refused(dir, "is not mode 0700"));
            }
            if dir.canonicalize()? != *dir {
                return Err(refused(dir, "has a symlinked ancestor"));
            }
        }
        Ok(())
    }

    pub fn bot(&self) -> &BotId {
        &self.bot
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn temp(&self) -> &Path {
        &self.temp
    }

    pub fn config(&self) -> &Path {
        &self.config
    }

    pub fn session(&self) -> &Path {
        &self.session
    }

    fn dirs(&self) -> [&PathBuf; 5] {
        [
            &self.root,
            &self.home,
            &self.temp,
            &self.config,
            &self.session,
        ]
    }
}

fn refused(dir: &Path, reason: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("{} {reason}", dir.display()),
    )
}

/// Creates `name` under the open directory `parent` as 0700, or opens it, and tightens it through its own descriptor.
/// Security invariant: no step follows a symlink at `name`, so a link planted between creating and tightening is
/// refused instead of having its target's mode changed.
fn private_dir_at(parent: &OwnedFd, name: &Path, shown: &Path) -> io::Result<OwnedFd> {
    match rustix::fs::mkdirat(parent, name, Mode::RWXU) {
        Ok(()) | Err(rustix::io::Errno::EXIST) => {}
        Err(error) => return Err(error.into()),
    }
    let dir = rustix::fs::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|error| match error {
        rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR => refused(shown, "is not a directory"),
        other => other.into(),
    })?;
    let metadata = rustix::fs::fstat(&dir)?;
    if rustix::fs::FileType::from_raw_mode(metadata.st_mode) != rustix::fs::FileType::Directory {
        return Err(refused(shown, "is not a directory"));
    }
    if metadata.st_uid != rustix::process::geteuid().as_raw() {
        return Err(refused(shown, "is owned by another user"));
    }
    rustix::fs::fchmod(&dir, Mode::RWXU)?;
    Ok(dir)
}
