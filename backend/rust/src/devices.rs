mod pairing;
pub use pairing::{
    PairingError, PairingReceipt, PairingRedemption, PairingRegistration, PairingWindow,
};

use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use serde_json::{Number, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use subtle::ConstantTimeEq;
use tempfile::NamedTempFile;

const MAX_DEVICE_FILE_BYTES: u64 = 128 * 1024;

#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DeviceRoute {
    Any,
    Local,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicDevice {
    pub id: String,
    name: Box<RawValue>,
    pub created_at: Number,
    pub last_seen_at: Number,
    pub cloud_desktop_access: bool,
    pub browser_control_access: bool,
    pub routes: DeviceRoute,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub e2e_at: Option<Number>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredDevice {
    #[serde(flatten)]
    public: PublicDevice,
    token_hash: String,
}

pub struct DeviceStore {
    path: PathBuf,
    devices: Vec<StoredDevice>,
    pairing: pairing::Pairing,
    pending_ratchet: bool,
    lock: File,
}

impl DeviceStore {
    pub fn open(directory: &Path, now_ms: u64) -> io::Result<Self> {
        let now = timestamp(now_ms)?;
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(directory)?;
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(directory.join("devices.rust.lock"))?;
        lock.try_lock()?;
        let mut store = Self {
            path: directory.join("devices.json"),
            devices: Vec::new(),
            pairing: pairing::Pairing::default(),
            pending_ratchet: false,
            lock,
        };
        store.devices = read_devices(&store.path, &now)?;
        Ok(store)
    }

    pub fn list(&self) -> impl Iterator<Item = &PublicDevice> {
        self.devices.iter().map(|device| &device.public)
    }

    pub fn authenticate(&self, bearer: &str) -> Option<&PublicDevice> {
        if bearer.is_empty() {
            return None;
        }
        let presented = Sha256::digest(bearer.as_bytes());
        self.devices.iter().find_map(|device| {
            let stored = decode_digest(&device.token_hash)?;
            bool::from(stored.ct_eq(presented.as_slice())).then_some(&device.public)
        })
    }

    pub(crate) fn noise_credentials(
        &self,
        local_only_allowed: bool,
    ) -> impl Iterator<Item = (&PublicDevice, [u8; 32])> {
        self.devices.iter().filter_map(move |device| {
            if (!local_only_allowed && device.public.routes == DeviceRoute::Local)
                || device
                    .token_hash
                    .bytes()
                    .any(|byte| byte.is_ascii_uppercase())
            {
                return None;
            }
            Some((&device.public, decode_digest(&device.token_hash)?))
        })
    }

    pub fn set_route(&mut self, id: &str, route: DeviceRoute) -> io::Result<bool> {
        self.update(id, |device| device.routes = route)
    }

    pub fn set_cloud_desktop_access(&mut self, id: &str, allowed: bool) -> io::Result<bool> {
        self.update(id, |device| device.cloud_desktop_access = allowed)
    }

    pub fn set_browser_control_access(&mut self, id: &str, allowed: bool) -> io::Result<bool> {
        self.update(id, |device| device.browser_control_access = allowed)
    }

    pub fn mark_encrypted(&mut self, id: &str, now_ms: u64) -> io::Result<bool> {
        let Some(device) = self
            .devices
            .iter_mut()
            .find(|device| device.public.id == id)
        else {
            return Ok(false);
        };
        if device.public.e2e_at.is_none() {
            // Never undo the live downgrade guard after a failed disk write.
            device.public.e2e_at = Some(timestamp(now_ms)?);
            self.pending_ratchet = true;
        }
        if self.pending_ratchet {
            persist(&self.path, &self.devices)?;
            self.pending_ratchet = false;
        }
        Ok(true)
    }

    pub fn revoke(&mut self, id: &str) -> io::Result<bool> {
        let mut next = self.devices.clone();
        next.retain(|device| device.public.id != id);
        if next.len() == self.devices.len() {
            return Ok(false);
        }
        self.commit(next)?;
        Ok(true)
    }

    fn update(&mut self, id: &str, change: impl FnOnce(&mut PublicDevice)) -> io::Result<bool> {
        let mut next = self.devices.clone();
        let Some(device) = next.iter_mut().find(|device| device.public.id == id) else {
            return Ok(false);
        };
        change(&mut device.public);
        self.commit(next)?;
        Ok(true)
    }

    fn commit(&mut self, next: Vec<StoredDevice>) -> io::Result<()> {
        persist(&self.path, &next)?;
        self.devices = next;
        self.pending_ratchet = false;
        Ok(())
    }
}

impl Drop for DeviceStore {
    fn drop(&mut self) {
        // flock survives close while a forked process still holds the same descriptor.
        let _ = self.lock.unlock();
    }
}

fn timestamp(value: u64) -> io::Result<Number> {
    if value == 0 || value >= (1 << 53) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid device timestamp",
        ));
    }
    Ok(value.into())
}

fn read_devices(path: &Path, now: &Number) -> io::Result<Vec<StoredDevice>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "device store is not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_DEVICE_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_DEVICE_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "device store exceeds size limit",
        ));
    }
    #[derive(Deserialize)]
    struct DeviceFile<'a> {
        #[serde(borrow)]
        devices: Vec<&'a RawValue>,
    }
    let file: DeviceFile<'_> = serde_json::from_slice(&bytes)?;
    Ok(file
        .devices
        .into_iter()
        .filter_map(|row| normalize_device(row, now))
        .collect())
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct SavedDevice<'a> {
    id: Value,
    token_hash: Value,
    #[serde(borrow)]
    name: Option<&'a RawValue>,
    created_at: Value,
    last_seen_at: Value,
    cloud_desktop_access: Value,
    browser_control_access: Value,
    routes: Value,
    e2e_at: Value,
}

fn normalize_device(row: &RawValue, now: &Number) -> Option<StoredDevice> {
    let row: SavedDevice<'_> = serde_json::from_str(row.get()).ok()?;
    let id = row.id.as_str()?.to_owned();
    let token_hash = row.token_hash.as_str()?.to_owned();
    let created_at = positive(row.created_at).unwrap_or_else(|| now.clone());
    let last_seen_at = positive(row.last_seen_at).unwrap_or_else(|| created_at.clone());
    Some(StoredDevice {
        public: PublicDevice {
            id,
            name: device_label(row.name),
            created_at,
            last_seen_at,
            cloud_desktop_access: row.cloud_desktop_access == true,
            browser_control_access: row.browser_control_access == true,
            routes: match row.routes.as_str() {
                Some("local") => DeviceRoute::Local,
                _ => DeviceRoute::Any,
            },
            e2e_at: positive(row.e2e_at),
        },
        token_hash,
    })
}

fn positive(value: Value) -> Option<Number> {
    match value {
        Value::Number(number) if number.as_f64().is_some_and(|n| n > 0.0) => Some(number),
        _ => None,
    }
}

fn device_label(raw: Option<&RawValue>) -> Box<RawValue> {
    if let Some(raw) = raw.filter(|label| label.get().starts_with('"')) {
        return match serde_json::from_str::<String>(raw.get()) {
            Ok(name) => clean_name(&name),
            // Node can save one half of a surrogate pair when truncating the label to 60 UTF-16 units.
            Err(_) => raw.to_owned(),
        };
    }
    to_raw_value("Companion").expect("serialize the default device label")
}

fn clean_name(value: &str) -> Box<RawValue> {
    let cleaned = value
        .chars()
        .map(|ch| if ch < ' ' || ch == '\u{7f}' { ' ' } else { ch })
        .collect::<String>();
    let name =
        cleaned.trim_matches(|ch: char| ch == '\u{feff}' || (ch.is_whitespace() && ch != '\u{85}'));
    let mut units = 0;
    for (index, ch) in name.char_indices() {
        if units + ch.len_utf16() > 60 {
            if units == 59 {
                let surrogate = ch.encode_utf16(&mut [0; 2])[0];
                let prefix = serde_json::to_string(&name[..index]).expect("serialize label prefix");
                let escaped = format!("{}\\u{surrogate:04x}\"", &prefix[..prefix.len() - 1]);
                return RawValue::from_string(escaped).expect("serialize UTF-16 label");
            }
            return to_raw_value(&name[..index]).expect("serialize truncated label");
        }
        units += ch.len_utf16();
    }
    to_raw_value(if name.is_empty() { "Companion" } else { name }).expect("serialize device label")
}

fn decode_digest(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut bytes = [0; 32];
    let (pairs, _) = text.as_bytes().as_chunks::<2>();
    for (out, pair) in bytes.iter_mut().zip(pairs) {
        let hi = char::from(pair[0]).to_digit(16)?;
        let lo = char::from(pair[1]).to_digit(16)?;
        *out = ((hi << 4) | lo) as u8;
    }
    Some(bytes)
}

fn persist(path: &Path, devices: &[StoredDevice]) -> io::Result<()> {
    #[derive(Serialize)]
    struct FileContents<'a> {
        devices: &'a [StoredDevice],
    }
    let directory = path.parent().expect("device store has a parent directory");
    let mut staged = NamedTempFile::new_in(directory)?;
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    {
        let mut buffered = BufWriter::new(staged.as_file_mut());
        serde_json::to_writer_pretty(&mut buffered, &FileContents { devices })?;
        buffered.flush()?;
    }
    if staged.as_file().metadata()?.len() > MAX_DEVICE_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "device store exceeds size limit",
        ));
    }
    staged.as_file().sync_all()?;
    staged.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_750_000_001_000;

    fn hash(token: &str) -> String {
        Sha256::digest(token.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn store_with_device() -> (tempfile::TempDir, DeviceStore) {
        let dir = tempfile::tempdir().unwrap();
        let contents = serde_json::json!({
            "devices": [{
                "id": "dev-1", "name": "Phone", "createdAt": 1, "lastSeenAt": 2,
                "cloudDesktopAccess": false, "browserControlAccess": false,
                "routes": "local", "tokenHash": hash("token-abc"),
            }],
        });
        fs::write(
            dir.path().join("devices.json"),
            serde_json::to_vec(&contents).unwrap(),
        )
        .unwrap();
        let store = DeviceStore::open(dir.path(), NOW).unwrap();
        (dir, store)
    }

    #[test]
    fn dropping_the_owner_unlocks_even_with_an_inherited_descriptor() {
        let (dir, store) = store_with_device();
        let inherited = store.lock.try_clone().unwrap();
        assert!(matches!(
            DeviceStore::open(dir.path(), NOW),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock
        ));
        drop(store);
        let reopened = DeviceStore::open(dir.path(), NOW).unwrap();
        drop(inherited);
        assert_eq!(reopened.list().count(), 1);
    }

    #[test]
    fn authentication_and_updates_roundtrip() {
        let (_dir, mut store) = store_with_device();
        assert_eq!(store.list().count(), 1);
        assert!(store.authenticate("").is_none());
        assert!(store.authenticate("token-xyz").is_none());
        assert_eq!(store.authenticate("token-abc").unwrap().id, "dev-1");
        assert_eq!(
            store.noise_credentials(true).count(),
            1,
            "local device allowed on loopback"
        );
        assert_eq!(
            store.noise_credentials(false).count(),
            0,
            "local device withheld remotely"
        );

        assert!(store.set_route("dev-1", DeviceRoute::Any).unwrap());
        assert!(!store.set_route("ghost", DeviceRoute::Any).unwrap());
        assert_eq!(store.noise_credentials(false).count(), 1);
        assert!(store.set_cloud_desktop_access("dev-1", true).unwrap());
        assert!(store.set_browser_control_access("dev-1", true).unwrap());
        let device = store.authenticate("token-abc").unwrap();
        assert!(device.cloud_desktop_access && device.browser_control_access);

        assert!(store.mark_encrypted("dev-1", 0).is_err());
        assert!(store.mark_encrypted("dev-1", NOW).unwrap());
        assert!(store.authenticate("token-abc").unwrap().e2e_at.is_some());
        assert!(!store.mark_encrypted("ghost", NOW).unwrap());

        assert!(!store.revoke("ghost").unwrap());
        assert!(store.revoke("dev-1").unwrap());
        assert_eq!(store.list().count(), 0);
    }

    #[test]
    fn store_guards_reject_bad_files_and_times() {
        assert!(timestamp(0).is_err());
        assert!(timestamp((1 << 53) - 1).is_ok());
        assert!(timestamp(1 << 53).is_err());
        assert!(DeviceStore::open(tempfile::tempdir().unwrap().path(), 0).is_err());
        assert!(decode_digest(&"a".repeat(63)).is_none());
        assert!(decode_digest(&"z".repeat(64)).is_none());
        assert!(decode_digest(&hash("x")).is_some());

        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("devices.json");
        fs::create_dir(&sub).unwrap();
        assert!(read_devices(&sub, &NOW.into()).is_err());

        let big = dir.path().join("big.json");
        fs::write(&big, vec![b'x'; (MAX_DEVICE_FILE_BYTES + 1) as usize]).unwrap();
        assert!(read_devices(&big, &NOW.into()).is_err());
        assert!(
            read_devices(&dir.path().join("missing.json"), &NOW.into())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn labels_are_cleaned_and_truncated() {
        let label = |raw: &str| device_label(Some(&RawValue::from_string(raw.to_owned()).unwrap()));
        assert_eq!(label("\"  A\\u0001B  \"").get(), "\"A B\"");
        assert_eq!(
            device_label(None).get(),
            "\"Companion\"",
            "missing label defaults"
        );
        let long = format!("\"{}\"", "x".repeat(80));
        let truncated = label(&long);
        assert!(truncated.get().len() <= 62, "{}", truncated.get());
        let emoji = format!("\"{}{}\"", "a".repeat(59), "🧪");
        assert!(!label(&emoji).get().is_empty());
    }
}
