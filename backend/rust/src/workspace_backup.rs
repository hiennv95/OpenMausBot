//! The encrypted `.ombbackup` container: `OMB-WORKSPACE-1\n`, a 16-byte salt, a 12-byte IV, the
//! AES-256-GCM body (keyed by scrypt N=2^17, r=8, p=1, the header as AAD) and the 16-byte tag.
mod apply;
mod export;
pub(crate) mod gcm;
mod js_json;
mod paths;
mod scrypt;
mod stage;
mod tar;

pub use apply::{
    ApplyOptions, RESTORE_START_LIMIT, apply_pending, check_journal, commit_pending, read_last,
    read_pending_metadata, read_staged_metadata, remove_job, start_pending,
};
pub use export::{Created, ExportOptions, create, create_cancellable};
pub use paths::RestorePaths;
pub use stage::{Staged, stage};
#[doc(hidden)]
pub use stage::{check_manifest, check_tar};

use gcm::{Gcm, TAG_BYTES};
use rustix::fs::OFlags;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::Path;
use zeroize::Zeroizing;

const MAGIC: &[u8; 16] = b"OMB-WORKSPACE-1\n";
const SALT_BYTES: usize = 16;
const IV_BYTES: usize = 12;
const HEADER_BYTES: usize = MAGIC.len() + SALT_BYTES + IV_BYTES;
pub const MAX_WORKSPACE_BACKUP_BYTES: u64 = 50 * 1024 * 1024 * 1024;
pub const MAX_WORKSPACE_BACKUP_UPLOAD_BYTES: u64 = MAX_WORKSPACE_BACKUP_BYTES + 256 * 1024 * 1024;
const CHUNK: usize = 1024 * 1024;

#[derive(Debug)]
pub enum BackupError {
    BadPassword,
    Oversized,
    NotABackup,
    Damaged,
    /// A refusal with its own text: the workspace holds something this backup cannot carry.
    Refused(String),
    Io(io::Error),
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::BadPassword => "Use a backup password of at least 12 characters (at most 1024 bytes).",
            Self::Oversized => "Invalid or oversized workspace backup file.",
            Self::NotABackup => "This is not a supported encrypted workspace backup.",
            Self::Damaged => "The backup password is incorrect, or the backup file is damaged. Nothing was restored.",
            Self::Refused(text) => text.as_str(),
            Self::Io(error) => return error.fmt(f),
        })
    }
}

impl From<io::Error> for BackupError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Node counts UTF-16 code units for the minimum and UTF-8 bytes for the maximum.
fn check_password(password: &str) -> Result<(), BackupError> {
    if password.encode_utf16().count() < 12 || password.len() > 1024 {
        return Err(BackupError::BadPassword);
    }
    Ok(())
}

fn key(password: &str, salt: &[u8]) -> Result<Zeroizing<[u8; 32]>, BackupError> {
    check_password(password)?;
    let mut key = Zeroizing::new([0u8; 32]);
    scrypt::scrypt(password.as_bytes(), salt, 131_072, 8, 1, &mut *key)
        .map_err(|_| BackupError::BadPassword)?;
    Ok(key)
}

fn read_chunk(input: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match input.read(&mut buffer[filled..])? {
            0 => break,
            count => filled += count,
        }
    }
    Ok(filled)
}

/// Encrypts `plaintext` into a new file at `path` (mode 0600, never an existing file). Blocking and
/// 128 MiB while the key is derived: call it from `spawn_blocking`.
pub fn seal(
    password: &str,
    plaintext: &mut impl Read,
    path: &Path,
    salt: [u8; SALT_BYTES],
    iv: [u8; IV_BYTES],
) -> Result<(), BackupError> {
    let key = key(password, &salt)?;
    let mut header = [0u8; HEADER_BYTES];
    header[..16].copy_from_slice(MAGIC);
    header[16..32].copy_from_slice(&salt);
    header[32..].copy_from_slice(&iv);
    let mut gcm = Gcm::new(&key, &iv, &header);
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    out.write_all(&header)?;
    let mut buffer = Zeroizing::new(vec![0u8; CHUNK]);
    loop {
        let count = read_chunk(plaintext, &mut buffer)?;
        if count == 0 {
            break;
        }
        gcm.encrypt(&mut buffer[..count])
            .map_err(|_| BackupError::Oversized)?;
        out.write_all(&buffer[..count])?;
    }
    out.write_all(&gcm.seal())?;
    out.sync_all()?;
    Ok(())
}

fn body(
    file: &File,
    length: u64,
    mut each: impl FnMut(&mut [u8]) -> Result<(), BackupError>,
) -> Result<(), BackupError> {
    let mut buffer = Zeroizing::new(vec![0u8; CHUNK]);
    let mut at = HEADER_BYTES as u64;
    while at < length {
        let count = ((length - at) as usize).min(CHUNK);
        file.read_exact_at(&mut buffer[..count], at)?;
        each(&mut buffer[..count])?;
        at += count as u64;
    }
    Ok(())
}

/// Decrypts `input` into a new private file at `staging`. The tag is checked over the whole body
/// first and again as it is decrypted, in case the file changed; a failure leaves no staging file.
/// Blocking and 128 MiB while the key is derived: call it from `spawn_blocking`.
pub fn open(input: &Path, password: &str, staging: &Path) -> Result<(), BackupError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(OFlags::NOFOLLOW.bits() as i32)
        .open(input)?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.size() < (HEADER_BYTES + TAG_BYTES) as u64
        || meta.size() > MAX_WORKSPACE_BACKUP_UPLOAD_BYTES
    {
        return Err(BackupError::Oversized);
    }
    let length = meta.size() - TAG_BYTES as u64;
    let mut header = [0u8; HEADER_BYTES];
    let mut tag = [0u8; TAG_BYTES];
    file.read_exact_at(&mut header, 0)?;
    file.read_exact_at(&mut tag, length)?;
    if &header[..16] != MAGIC {
        return Err(BackupError::NotABackup);
    }
    let key = key(password, &header[16..32])?;
    let iv: [u8; IV_BYTES] = header[32..].try_into().expect("12 bytes");
    let mut check = Gcm::new(&key, &iv, &header);
    body(&file, length, |bytes| {
        check.authenticate(bytes).map_err(|_| BackupError::Damaged)
    })?;
    if !check.verify(&tag) {
        return Err(BackupError::Damaged);
    }
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(staging)?;
    let mut gcm = Gcm::new(&key, &iv, &header);
    let written = body(&file, length, |bytes| {
        gcm.decrypt(bytes).map_err(|_| BackupError::Damaged)?;
        out.write_all(bytes)?;
        Ok(())
    })
    .and_then(|()| {
        if !gcm.verify(&tag) {
            return Err(BackupError::Damaged);
        }
        Ok(out.sync_all()?)
    });
    if written.is_err() {
        let _ = std::fs::remove_file(staging);
    }
    written
}
