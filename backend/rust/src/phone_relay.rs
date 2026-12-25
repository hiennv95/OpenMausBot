use crate::companion::HostKey;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use p256::SecretKey;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs::{self, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use tempfile::NamedTempFile;
use zeroize::Zeroizing;

pub const KEY_FILE: &str = "phone-relay-key.json";
pub const PHONES_FILE: &str = "phone-relay-phones.json";
pub const MAX_RELAY_PHONES: usize = 20;
pub const MAX_SESSIONS_PER_PHONE: usize = 4;
const MAX_PHONE_ID_UNITS: usize = 128;

/// Every phone paired through the relay pinned the public half of this key from its QR, so the file is created once
/// with mode 0600 and never replaced; a file that is not a key is left as it is.
pub fn relay_key(directory: &Path) -> io::Result<HostKey> {
    let path = directory.join(KEY_FILE);
    match HostKey::load(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        loaded => return loaded,
    }
    let private = generate_private()?;
    let text = Zeroizing::new(format!(
        "{{\"v\":1,\"privateKey\":\"{}\"}}\n",
        URL_SAFE_NO_PAD.encode(private.as_ref())
    ));
    let staged = stage(directory, text.as_bytes())?;
    match staged.persist_noclobber(&path) {
        Ok(_) => {}
        Err(taken) if taken.error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(taken) => return Err(taken.error),
    }
    HostKey::load(&path)
}

fn generate_private() -> io::Result<Zeroizing<[u8; 32]>> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    loop {
        getrandom::fill(bytes.as_mut()).map_err(io::Error::other)?;
        if SecretKey::from_slice(bytes.as_ref()).is_ok() {
            return Ok(bytes);
        }
    }
}

fn stage(directory: &Path, bytes: &[u8]) -> io::Result<NamedTempFile> {
    let mut staged = NamedTempFile::new_in(directory)?;
    staged
        .as_file()
        .set_permissions(Permissions::from_mode(0o600))?;
    staged.write_all(bytes)?;
    staged.as_file().sync_all()?;
    Ok(staged)
}

/// The ids of phones that paired through the relay, in the order they paired.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RelayPhones(Vec<String>);

impl RelayPhones {
    /// A missing or unreadable file, or one of another version, is an empty list.
    pub fn read(directory: &Path) -> Self {
        #[derive(Deserialize)]
        struct File {
            v: Option<Value>,
            phones: Option<Value>,
        }
        let Ok(bytes) = fs::read(directory.join(PHONES_FILE)) else {
            return Self::default();
        };
        let Ok(file) = crate::json_input::from_slice::<File>(&bytes) else {
            return Self::default();
        };
        if file.v.as_ref().and_then(Value::as_f64) != Some(1.0) {
            return Self::default();
        }
        let Some(Value::Array(phones)) = file.phones else {
            return Self::default();
        };
        let mut list = Self::default();
        for phone in phones {
            if let Value::String(id) = phone
                && id.encode_utf16().count() <= MAX_PHONE_ID_UNITS
            {
                list.add(id);
            }
        }
        list
    }

    pub fn write(&self, directory: &Path) -> io::Result<()> {
        let mut text = serde_json::to_string(&serde_json::json!({ "v": 1, "phones": self.0 }))
            .map_err(io::Error::other)?;
        text.push('\n');
        stage(directory, text.as_bytes())?
            .persist(directory.join(PHONES_FILE))
            .map_err(|taken| taken.error)?;
        Ok(())
    }

    pub fn ids(&self) -> &[String] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.0.iter().any(|known| known == id)
    }

    pub fn add(&mut self, id: String) -> bool {
        if self.contains(&id) {
            return false;
        }
        self.0.push(id);
        true
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.0.len();
        self.0.retain(|known| known != id);
        self.0.len() != before
    }

    /// Drops phones whose session is gone; true when the list changed and must be written back.
    pub fn keep_live(&mut self, live: &BTreeSet<String>) -> bool {
        let before = self.0.len();
        self.0.retain(|id| live.contains(id));
        self.0.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn creates_the_key_once_with_mode_0600_and_reuses_it() {
        let folder = tempfile::tempdir().unwrap();
        let first = relay_key(folder.path()).unwrap();
        let file = folder.path().join(KEY_FILE);
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o600);
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.starts_with("{\"v\":1,\"privateKey\":\"") && text.ends_with("\"}\n"));
        let second = relay_key(folder.path()).unwrap();
        assert_eq!(first.public_key(), second.public_key());
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
    }

    #[test]
    fn leaves_a_file_that_is_not_a_key_as_it_is() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join(KEY_FILE);
        fs::write(&file, "{\"v\":2,\"privateKey\":\"x\"}").unwrap();
        assert!(relay_key(folder.path()).is_err());
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "{\"v\":2,\"privateKey\":\"x\"}"
        );
    }

    #[test]
    fn reads_phone_ids_as_node_does() {
        let folder = tempfile::tempdir().unwrap();
        let long = "a".repeat(129);
        fs::write(
            folder.path().join(PHONES_FILE),
            format!("{{\"v\":1,\"phones\":[\"one\",7,\"two\",\"one\",\"{long}\"]}}"),
        )
        .unwrap();
        assert_eq!(RelayPhones::read(folder.path()).ids(), ["one", "two"]);
        fs::write(
            folder.path().join(PHONES_FILE),
            "{\"v\":2,\"phones\":[\"one\"]}",
        )
        .unwrap();
        assert!(RelayPhones::read(folder.path()).is_empty());
        fs::write(folder.path().join(PHONES_FILE), "not json").unwrap();
        assert!(RelayPhones::read(folder.path()).is_empty());
    }

    #[test]
    fn writes_what_node_writes_and_prunes_gone_sessions() {
        let folder = tempfile::tempdir().unwrap();
        let mut phones = RelayPhones::default();
        assert!(phones.add("one".into()));
        assert!(phones.add("two".into()));
        assert!(!phones.add("one".into()));
        assert!(phones.keep_live(&BTreeSet::from(["two".to_owned()])));
        phones.write(folder.path()).unwrap();
        let file = folder.path().join(PHONES_FILE);
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "{\"v\":1,\"phones\":[\"two\"]}\n"
        );
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o600);
        assert_eq!(RelayPhones::read(folder.path()), phones);
    }
}
