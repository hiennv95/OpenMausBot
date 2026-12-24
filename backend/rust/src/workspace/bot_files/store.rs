//! A bot's file copied into the attachment store (pinned Node server/bot-attachment.ts `saveBotAttachment`, with the store's
//! `saveFile` and `saveImage`). The source is read once: what is hashed is what is stored, so a name made from the bytes
//! always names them, even when the file changes while it is read.
use hmac::{Hmac, Mac};
use rustix::fs::{AtFlags, Mode, OFlags, linkat, openat};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use super::source::{Opened, Refused};
use crate::workspace::attachments::{
    FILE_MAX_BYTES, IMAGE_MAX_BYTES, attachments_max_bytes, digest, ensure_dir, file_extension,
    image_extension, remove_upload, sanitized_name, store_full, store_usage,
};
use crate::workspace::history::message_file::mime_of;

pub(crate) const SUPPORTED_TYPES: &str = "images (png, jpg, gif, webp), video (mp4, webm, mov), audio (mp3, m4a, aac, wav, ogg, opus, flac), pdf, Word/Excel/PowerPoint and OpenDocument files, csv, tsv, txt, md, json, rtf, code and config files (ts, tsx, js, jsx, py, go, rs, java, c, cpp, css, sql, sh, yaml, toml and the like), and archives (zip, rar, 7z, tar, gz, tgz, bz2, xz)";
const CODE_MIME: &str = "text/plain; charset=utf-8";
const CODE_EXTENSIONS: &[&str] = &[
    "ts", "mts", "cts", "tsx", "js", "mjs", "cjs", "jsx", "jsonc", "json5", "py", "rb", "go", "rs",
    "java", "kt", "kts", "swift", "dart", "c", "h", "cc", "cpp", "cxx", "hpp", "cs", "php", "lua",
    "r", "sh", "bash", "zsh", "fish", "css", "scss", "sass", "less", "yaml", "yml", "toml", "xml",
    "sql", "graphql", "gql", "proto",
];
const KEY_FILE: &str = "attachment-names.key";

type Refusal = Refused;

fn refuse(status: u16, message: impl Into<String>) -> Refusal {
    Refused::new(status, message)
}

fn extension_of(name: &str) -> String {
    let at = name.rfind('.').filter(|at| *at + 1 < name.len());
    match at {
        Some(at)
            if name[at + 1..]
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric()) =>
        {
            name[at + 1..].to_lowercase()
        }
        _ => String::new(),
    }
}

pub(crate) fn is_code_name(name: &str) -> bool {
    CODE_EXTENSIONS.contains(&extension_of(name).as_str())
}

/// This install's secret for stored names made from bytes. Security: the store serves a file to whoever knows its name, so a
/// name must not be computable from the file alone; without this key it is not.
fn name_key(data_dir: &Path) -> io::Result<Vec<u8>> {
    let file = data_dir.join(KEY_FILE);
    std::fs::create_dir_all(data_dir)?;
    let made = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode_600()
        .open(&file);
    match made {
        Ok(mut key) => {
            let mut bytes = [0u8; 32];
            getrandom::fill(&mut bytes).map_err(|_| io::Error::other("no randomness"))?;
            key.write_all(&bytes)?;
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let key = std::fs::read(&file)?;
    if key.len() < 32 {
        return Err(io::Error::other("the attachment name key is damaged"));
    }
    Ok(key)
}

trait Mode600 {
    fn mode_600(&mut self) -> &mut Self;
}

impl Mode600 for std::fs::OpenOptions {
    fn mode_600(&mut self) -> &mut Self {
        std::os::unix::fs::OpenOptionsExt::mode(self, 0o600)
    }
}

/// The upload id the store keeps a file under when it is named by its bytes: a version-8 UUID cut from a keyed digest of their
/// SHA-256 and the stored extension, so the same bytes under another file type are another stored file.
pub(crate) fn content_upload_id(sha256: &str, extension: &str, key: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("any key length");
    mac.update(format!("{sha256}\0{extension}").as_bytes());
    let digest = mac.finalize().into_bytes();
    let mut hex: Vec<char> = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()
        .chars()
        .take(32)
        .collect();
    hex[12] = '8';
    hex[16] = ['8', '9', 'a', 'b'][hex[16].to_digit(16).unwrap_or(0) as usize % 4];
    let id: String = hex.into_iter().collect();
    format!(
        "{}-{}-{}-{}-{}",
        &id[..8],
        &id[8..12],
        &id[12..16],
        &id[16..20],
        &id[20..]
    )
}

pub(crate) struct Saved {
    /// The stored attachment as a message row carries it: `kind`, `path`, `mime`, `name`, `source`.
    pub attachment: Value,
    pub bytes: u64,
    /// With a name made from bytes: whether this call put them in the store.
    pub fresh: Option<bool>,
}

/// Directory parts are dropped, never trusted.
fn display_name(requested: Option<&str>, fallback: &str) -> String {
    let cleaned = requested
        .map(|name| name.trim().replace('\\', "/"))
        .unwrap_or_default();
    let name = cleaned.rsplit('/').next().unwrap_or("");
    let name = if cleaned.ends_with('/') { "" } else { name };
    if name.is_empty() {
        fallback.to_owned()
    } else {
        name.to_owned()
    }
}

fn normalized(mime: &str) -> String {
    mime.split(';').next().unwrap_or("").trim().to_lowercase()
}

/// Reads `file` into a partial of the store, hashing as it goes, and answers it with its size and digest.
fn spool(
    file: &mut File,
    directory: &File,
    partial: &str,
    limit: u64,
    limit_words: &str,
) -> Result<(u64, String), Refusal> {
    let mut out = File::from(
        openat(
            directory,
            partial,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(|_| refuse(500, "couldn't save that file"))?,
    );
    let mut hash = Sha256::new();
    let mut bytes = 0u64;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut reading = file.take(limit + 1);
    loop {
        let read = reading
            .read(&mut buffer)
            .map_err(|_| refuse(500, "couldn't save that file"))?;
        if read == 0 {
            break;
        }
        bytes += read as u64;
        if bytes > limit {
            return Err(refuse(413, limit_words.to_owned()));
        }
        if store_usage(directory).saturating_add(read as u64) > attachments_max_bytes() {
            let (status, message) = store_full(attachments_max_bytes());
            return Err(refuse(status.as_u16(), message));
        }
        hash.update(&buffer[..read]);
        out.write_all(&buffer[..read])
            .map_err(|_| refuse(500, "couldn't save that file"))?;
    }
    out.flush()
        .map_err(|_| refuse(500, "couldn't save that file"))?;
    Ok((bytes, format!("{:x}", hash.finalize())))
}

/// Copies an opened file into the store. `by_content` names the copy by its bytes, so the same file passed again is the same
/// stored file.
pub(crate) fn save(
    (data_dir, shown_dir): (&Path, &Path),
    mut opened: Opened,
    requested: Option<&str>,
    by_content: bool,
) -> Result<Saved, Refusal> {
    let store: PathBuf = data_dir.join("attachments");
    let code = is_code_name(&opened.name);
    let mime = if code {
        CODE_MIME.to_owned()
    } else {
        mime_of(Path::new(&opened.name)).to_owned()
    };
    let name = display_name(requested, &opened.name);
    let plain = normalized(&mime);
    let (image, other) = (image_extension(&plain), file_extension(&plain));
    if image.is_some() && opened.bytes > IMAGE_MAX_BYTES {
        return Err(refuse(
            413,
            format!("image exceeds {IMAGE_MAX_BYTES} bytes"),
        ));
    }
    if image.is_none() && other.is_none() {
        return Err(refuse(
            415,
            format!(
                "{} is not a supported attachment type. Supported: {SUPPORTED_TYPES}.",
                opened.name
            ),
        ));
    }
    if image.is_none() && opened.bytes > FILE_MAX_BYTES {
        return Err(refuse(413, format!("file exceeds {FILE_MAX_BYTES} bytes")));
    }
    let extension = image.or(other).expect("a supported type");
    let shown = if image.is_some() {
        name.clone()
    } else {
        let saved_name = sanitized_name(if name.is_empty() { &opened.name } else { &name }, &plain)
            .map_err(|(status, message)| refuse(status.as_u16(), message))?;
        if code {
            let wanted = if is_code_name(&name) {
                name.clone()
            } else {
                format!("{name}.{}", extension_of(&opened.name))
            };
            sanitized_name(&wanted, "")
                .map_err(|(status, message)| refuse(status.as_u16(), message))?
        } else {
            saved_name
        }
    };
    let directory = ensure_dir(&store).map_err(|_| refuse(500, "couldn't save that file"))?;
    let (limit, words) = if image.is_some() {
        (
            IMAGE_MAX_BYTES,
            format!("image exceeds {IMAGE_MAX_BYTES} bytes"),
        )
    } else {
        (
            FILE_MAX_BYTES,
            format!("file exceeds {FILE_MAX_BYTES} bytes"),
        )
    };
    let partial = format!(
        ".openmaus-upload-{}-{}.partial",
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4()
    );
    let spooled = spool(&mut opened.file, &directory, &partial, limit, &words);
    let (bytes, sha256) = match spooled {
        Ok(done) => done,
        Err(refusal) => {
            remove_upload(&directory, Path::new(&partial));
            return Err(refusal);
        }
    };
    if bytes == 0 {
        remove_upload(&directory, Path::new(&partial));
        return Err(refuse(
            400,
            if image.is_some() {
                "empty image"
            } else {
                "empty file"
            },
        ));
    }
    let id = if by_content {
        let key = name_key(data_dir).map_err(|error| {
            remove_upload(&directory, Path::new(&partial));
            refuse(500, error.to_string())
        })?;
        content_upload_id(&sha256, extension, &key)
    } else {
        uuid::Uuid::new_v4().to_string()
    };
    let target = format!("{id}{extension}");
    let linked = linkat(
        &directory,
        partial.as_str(),
        &directory,
        target.as_str(),
        AtFlags::empty(),
    );
    let fresh = match linked {
        Ok(()) => true,
        Err(rustix::io::Errno::EXIST) => {
            let kept = digest(&store.join(&target));
            let same = matches!(&kept, Ok((size, hex)) if *size == bytes && *hex == sha256);
            if !same {
                remove_upload(&directory, Path::new(&partial));
                return Err(match kept {
                    Err(_) => refuse(409, "attachment target exists and is not a regular file"),
                    Ok(_) => refuse(
                        409,
                        if image.is_some() {
                            "uploadId was already used for different image bytes"
                        } else {
                            "uploadId was already used for different file bytes"
                        },
                    ),
                });
            }
            false
        }
        Err(_) => {
            remove_upload(&directory, Path::new(&partial));
            return Err(refuse(500, "couldn't save that file"));
        }
    };
    remove_upload(&directory, Path::new(&partial));
    let stored = shown_dir
        .join("attachments")
        .join(&target)
        .to_string_lossy()
        .into_owned();
    let attachment = json!({
        "kind": if image.is_some() { "image" } else { "file" },
        "path": stored, "mime": plain, "name": shown, "source": opened.path,
    });
    Ok(Saved {
        attachment,
        bytes,
        fresh: by_content.then_some(fresh),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_made_from_bytes_is_keyed_and_versioned() {
        let key = [7u8; 32];
        let id = content_upload_id(&"ab".repeat(32), ".pdf", &key);
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "8");
        assert!("89ab".contains(&id[19..20]));
        assert_ne!(id, content_upload_id(&"ab".repeat(32), ".txt", &key));
        assert_ne!(id, content_upload_id(&"ab".repeat(32), ".pdf", &[8u8; 32]));
        assert_eq!(id, content_upload_id(&"ab".repeat(32), ".pdf", &key));
    }

    #[test]
    fn code_files_are_recognised_by_their_last_extension() {
        assert!(is_code_name("a.RS") && is_code_name("x.tar.ts"));
        assert!(
            !is_code_name("a.txt")
                && !is_code_name("rs")
                && !is_code_name("a.")
                && !is_code_name("a.r s")
        );
    }

    #[test]
    fn display_names_drop_directories() {
        assert_eq!(display_name(Some("a/b\\c.txt"), "f.txt"), "c.txt");
        assert_eq!(display_name(Some("  "), "f.txt"), "f.txt");
        assert_eq!(display_name(Some("dir/"), "f.txt"), "f.txt");
        assert_eq!(display_name(None, "f.txt"), "f.txt");
    }
}
