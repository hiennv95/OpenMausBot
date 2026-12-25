//! The pasted GitHub token in the saved-logins vault (pinned Node server/vault-store.ts `githubToken`, `setGithubToken`):
//! `logins.json.enc`, AES-256-GCM under SHA-256 of the hex key in `logins-key`, laid out as nonce, ciphertext, tag
//! (server/browser-sites.ts `encryptBrowserState`). Only the `github` field is changed; every other field is written back
//! as it was read.
//!
//! Security invariant: a token is never logged, never in an error and never in a route's answer.
use aes::Aes256;
use aes::cipher::{BlockEncrypt, KeyInit, KeyIvInit, StreamCipher, generic_array::GenericArray};
use ctr::Ctr32BE;
use ghash::{GHash, universal_hash::UniversalHash};
use omb_backend::memory::store::write_atomic;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::io;
use std::path::{Path, PathBuf};
use subtle::ConstantTimeEq;

const FILE: &str = "logins.json.enc";
const KEY_FILE: &str = "logins-key";
const NONCE: usize = 12;
const TAG: usize = 16;

pub(super) struct Saved {
    pub token: String,
    pub login: String,
}

pub(super) struct Vault {
    file: PathBuf,
    key_file: PathBuf,
}

/// The vault as read: none on disk, a document, or a file that exists but could not be opened (nothing is ever written
/// over that one).
enum Read {
    Missing,
    Whole(Map<String, Value>),
    Unreadable,
}

fn tag(key: &[u8; 32], nonce: &[u8; NONCE], text: &[u8]) -> [u8; TAG] {
    let aes = Aes256::new(GenericArray::from_slice(key));
    let mut h = GenericArray::from([0u8; 16]);
    aes.encrypt_block(&mut h);
    let mut j0 = [0u8; 16];
    j0[..NONCE].copy_from_slice(nonce);
    j0[15] = 1;
    let mut mask = GenericArray::from(j0);
    aes.encrypt_block(&mut mask);
    let mut hash = GHash::new(&h);
    hash.update_padded(text);
    let mut lengths = [0u8; 16];
    lengths[8..].copy_from_slice(&((text.len() as u64) * 8).to_be_bytes());
    hash.update(&[GenericArray::from(lengths)]);
    let mut out: [u8; TAG] = hash.finalize().into();
    for (byte, m) in out.iter_mut().zip(mask.iter()) {
        *byte ^= m;
    }
    out
}

fn keystream(key: &[u8; 32], nonce: &[u8; NONCE], text: &mut [u8]) {
    let mut counter = [0u8; 16];
    counter[..NONCE].copy_from_slice(nonce);
    counter[15] = 2;
    Ctr32BE::<Aes256>::new(
        GenericArray::from_slice(key),
        GenericArray::from_slice(&counter),
    )
    .apply_keystream(text);
}

fn open(key: &[u8; 32], data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < NONCE + TAG + 1 {
        return None;
    }
    let nonce: [u8; NONCE] = data[..NONCE].try_into().ok()?;
    let (body, seen) = data[NONCE..].split_at(data.len() - NONCE - TAG);
    if !bool::from(tag(key, &nonce, body).ct_eq(seen)) {
        return None;
    }
    let mut text = body.to_vec();
    keystream(key, &nonce, &mut text);
    Some(text)
}

fn seal(key: &[u8; 32], text: &[u8]) -> io::Result<Vec<u8>> {
    let mut nonce = [0u8; NONCE];
    getrandom::fill(&mut nonce).map_err(|_| io::Error::other("no random nonce"))?;
    let mut body = text.to_vec();
    keystream(key, &nonce, &mut body);
    let mut out = nonce.to_vec();
    out.extend_from_slice(&body);
    out.extend_from_slice(&tag(key, &nonce, &body));
    Ok(out)
}

fn hex_key(text: &str) -> Option<String> {
    let key = text.trim();
    (key.len() == 64
        && key
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
    .then(|| key.to_owned())
}

/// `stateKey`: SHA-256 of the hex text itself, not of the bytes it spells.
fn derived(hex: &str) -> [u8; 32] {
    Sha256::digest(hex.as_bytes()).into()
}

fn github_slot(value: &Value) -> bool {
    value.as_object().is_some_and(|slots| {
        slots.values().all(|slot| {
            slot.get("token")
                .and_then(Value::as_str)
                .is_some_and(|token| !token.is_empty())
                && slot.get("login").is_some_and(Value::is_string)
                && slot.get("savedAt").is_some_and(Value::is_number)
        })
    })
}

impl Vault {
    pub(super) fn at(directory: &Path) -> Self {
        Self {
            file: directory.join(FILE),
            key_file: directory.join(KEY_FILE),
        }
    }

    fn key(&self) -> Option<String> {
        std::fs::read_to_string(&self.key_file)
            .ok()
            .as_deref()
            .and_then(hex_key)
    }

    fn read(&self) -> Read {
        let data = match std::fs::read(&self.file) {
            Ok(data) => data,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Read::Missing,
            Err(_) => return Read::Unreadable,
        };
        let Some(key) = self.key() else {
            return Read::Unreadable;
        };
        let Some(text) = open(&derived(&key), &data) else {
            return Read::Unreadable;
        };
        match omb_backend::json_input::from_slice::<Value>(&text) {
            Ok(Value::Object(document))
                if document.get("version") == Some(&Value::from(1))
                    && document.get("logins").is_some_and(Value::is_array)
                    && document.get("github").is_none_or(github_slot) =>
            {
                Read::Whole(document)
            }
            _ => Read::Unreadable,
        }
    }

    pub(super) fn token(&self, audience: &str) -> Option<Saved> {
        let Read::Whole(document) = self.read() else {
            return None;
        };
        let slot = document.get("github")?.get(audience)?;
        Some(Saved {
            token: slot.get("token")?.as_str()?.to_owned(),
            login: slot.get("login")?.as_str()?.to_owned(),
        })
    }

    /// Refused (an error) where the file exists but could not be opened: writing would replace every login and secret.
    pub(super) fn set(
        &self,
        audience: &str,
        saved: Option<(&str, &str)>,
        now: u64,
    ) -> io::Result<()> {
        let mut document = match self.read() {
            Read::Missing => serde_json::from_value::<Map<String, Value>>(
                serde_json::json!({ "version": 1, "logins": [] }),
            )
            .map_err(io::Error::other)?,
            Read::Whole(document) => document,
            Read::Unreadable => {
                return Err(io::Error::other(
                    "the saved logins file could not be opened",
                ));
            }
        };
        let mut slots = match document.shift_remove("github") {
            Some(Value::Object(slots)) => slots,
            _ => Map::new(),
        };
        slots.shift_remove(audience);
        if let Some((token, login)) = saved {
            slots.insert(
                audience.to_owned(),
                serde_json::json!({ "token": token, "login": login, "savedAt": now }),
            );
        }
        if !slots.is_empty() {
            document.insert("github".into(), Value::Object(slots));
        }
        let key = match self.key() {
            Some(key) => key,
            None => {
                let mut bytes = [0u8; 32];
                getrandom::fill(&mut bytes).map_err(|_| io::Error::other("no random key"))?;
                let key: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
                write_atomic(&self.key_file, &format!("{key}\n"))?;
                key
            }
        };
        let text = serde_json::to_vec(&Value::Object(document)).map_err(io::Error::other)?;
        let sealed = seal(&derived(&key), &text)?;
        write_sealed(&self.file, &sealed)
    }
}

fn write_sealed(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sealed_document_opens_with_its_key_only() {
        let key = derived(&"ab".repeat(32));
        let sealed = seal(&key, b"{\"version\":1}").unwrap();
        assert_eq!(open(&key, &sealed).unwrap(), b"{\"version\":1}");
        assert!(open(&derived(&"cd".repeat(32)), &sealed).is_none());
    }

    #[test]
    fn the_token_slot_is_replaced_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::at(dir.path());
        vault
            .set("owner", Some(("ghp_fakefakefakefakefake", "someone")), 1)
            .unwrap();
        assert_eq!(vault.token("owner").unwrap().login, "someone");
        vault.set("owner", None, 2).unwrap();
        assert!(vault.token("owner").is_none());
    }
}
