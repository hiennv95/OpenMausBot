use super::policy::{BotId, BotPolicy};
use std::fs::{self, DirBuilder, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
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
        for dir in layout.dirs() {
            private_dir(dir)?;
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

fn private_dir(dir: &Path) -> io::Result<()> {
    match dir.symlink_metadata() {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(refused(dir, "is not a directory"));
            }
            if metadata.uid() != rustix::process::geteuid().as_raw() {
                return Err(refused(dir, "is owned by another user"));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            DirBuilder::new().mode(0o700).create(dir)?;
        }
        Err(error) => return Err(error),
    }
    fs::set_permissions(dir, Permissions::from_mode(0o700))
}
