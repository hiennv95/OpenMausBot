//! `POST /api/cloud-send/arrived` and `/home`: `moved-from.json`, where My Cloud keeps which computer its bots came from and
//! which webhooks it told their bots about. Pinned Node reads and writes the same file (server/cloud-send-arrived.ts).
//!
//! A line in a bot's chat for a webhook that moved needs the webhook store, which this server does not run. When any webhook
//! file names an id a request is about, the request is refused whole, and nothing is written or removed.

use rustix::fs::{AtFlags, Mode, OFlags, fchmod, openat, renameat, unlinkat};
use rustix::io::Errno;
use serde_json::Value;
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read, Write};

const FILE: &str = "moved-from.json";
const HOOKS: [&str; 2] = ["webhooks.json", "webhooks-events.json"];
const READ_MAX: usize = 16 * 1024 * 1024;
pub const BODY_MAX: usize = 64 * 1024;
const WEBHOOKS_MAX: usize = 500;
const COMPUTER_MAX: usize = 120;

fn id(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn ids(value: &Value) -> Option<Vec<String>> {
    value
        .as_array()
        .filter(|list| list.len() <= WEBHOOKS_MAX)?
        .iter()
        .map(|one| one.as_str().filter(|text| id(text)).map(str::to_owned))
        .collect()
}

fn trimmed(value: &Value) -> Option<String> {
    let text = super::audience::js_trim(value.as_str()?);
    (1..=COMPUTER_MAX)
        .contains(&text.chars().count())
        .then(|| text.to_owned())
}

pub struct Arrived {
    pub computer: String,
    pub webhooks: Vec<String>,
}

/// `{ v: 1, computer, webhooks, place? }`; None where Node's schema refuses it.
pub fn arrived_asked(body: &Value) -> Option<Arrived> {
    let object = body.as_object()?;
    (object.get("v")?.as_f64() == Some(1.0)).then_some(())?;
    if let Some(place) = object.get("place") {
        trimmed(place)?;
    }
    Some(Arrived {
        computer: trimmed(object.get("computer")?)?,
        webhooks: ids(object.get("webhooks")?)?,
    })
}

/// `{ v: 1, webhooks? }`: None where Node's schema refuses it, else the webhooks to tell about, if named.
pub fn home_asked(body: &Value) -> Option<Option<HashSet<String>>> {
    let object = body.as_object()?;
    (object.get("v")?.as_f64() == Some(1.0)).then_some(())?;
    match object.get("webhooks") {
        None => Some(None),
        Some(list) => Some(Some(ids(list)?.into_iter().collect())),
    }
}

struct Kept {
    at: i64,
    told: Vec<String>,
}

enum Seen {
    Absent,
    /// Something Node would read differently from here: a link, a folder, a pipe.
    Odd,
    /// The file's own words, or None where Node takes it for no record at all.
    Kept(Option<Kept>),
}

fn whole(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    (number.fract() == 0.0 && number.abs() <= 9_007_199_254_740_991.0).then_some(number as i64)
}

fn read_file(root: &File, name: &str) -> io::Result<Option<Option<Vec<u8>>>> {
    let opened = openat(
        root,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    );
    let file = match opened {
        Ok(file) => File::from(file),
        Err(Errno::NOENT) => return Ok(None),
        Err(Errno::LOOP | Errno::NXIO) => return Ok(Some(None)),
        Err(error) => return Err(error.into()),
    };
    if !file.metadata()?.is_file() {
        return Ok(Some(None));
    }
    let mut bytes = Vec::new();
    (&file).take(READ_MAX as u64 + 1).read_to_end(&mut bytes)?;
    Ok(Some((bytes.len() <= READ_MAX).then_some(bytes)))
}

fn seen(root: &File) -> io::Result<Seen> {
    let Some(read) = read_file(root, FILE)? else {
        return Ok(Seen::Absent);
    };
    let Some(bytes) = read else {
        return Ok(Seen::Odd);
    };
    let record = crate::json_input::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|raw| {
            let object = raw.as_object()?;
            object
                .get("computer")?
                .as_str()
                .filter(|computer| !super::audience::js_trim(computer).is_empty())?;
            let at = whole(object.get("at")?)?;
            let told = object
                .get("told")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(|one| one.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            Some(Kept { at, told })
        });
    Ok(Seen::Kept(record))
}

fn strings(value: &Value, wanted: &HashSet<&str>) -> bool {
    match value {
        Value::String(text) => wanted.contains(text.as_str()),
        Value::Array(list) => list.iter().any(|one| strings(one, wanted)),
        Value::Object(map) => map
            .iter()
            .any(|(key, one)| wanted.contains(key.as_str()) || strings(one, wanted)),
        _ => false,
    }
}

/// Whether a webhook file mentions any of these ids, or cannot be read the way Node reads it.
fn hooks_name(root: &File, wanted: &HashSet<&str>) -> io::Result<bool> {
    if wanted.is_empty() {
        return Ok(false);
    }
    for name in HOOKS {
        match read_file(root, name)? {
            None => {}
            Some(None) => return Ok(true),
            Some(Some(bytes)) => {
                if crate::json_input::from_slice::<Value>(&bytes)
                    .is_ok_and(|parsed| strings(&parsed, wanted))
                {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

fn save(root: &File, bytes: &[u8]) -> io::Result<()> {
    let staging = format!("{FILE}.{}.{}.tmp", std::process::id(), uuid::Uuid::new_v4());
    let mode = Mode::RUSR | Mode::WUSR;
    let mut file = File::from(openat(
        root,
        staging.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
        mode,
    )?);
    let saved = fchmod(&file, mode)
        .map_err(io::Error::from)
        .and_then(|()| file.write_all(bytes))
        .and_then(|()| file.sync_all())
        .and_then(|()| Ok(renameat(root, staging.as_str(), root, FILE)?));
    if saved.is_err() {
        let _ = unlinkat(root, staging.as_str(), AtFlags::empty());
    }
    saved
}

/// `Some(0)`: nobody was told, as nothing here names a webhook. None: this server cannot tell a bot, so nothing was written.
pub fn arrive(root: &File, asked: &Arrived, now: u64) -> io::Result<Option<usize>> {
    let kept = match seen(root)? {
        Seen::Odd => return Ok(None),
        Seen::Absent => None,
        Seen::Kept(record) => record,
    };
    let wanted: HashSet<&str> = asked.webhooks.iter().map(String::as_str).collect();
    if hooks_name(root, &wanted)? {
        return Ok(None);
    }
    let mut told: Vec<String> = Vec::new();
    for one in kept.as_ref().map_or(&[][..], |kept| &kept.told[..]) {
        if !told.contains(one) {
            told.push(one.clone());
        }
    }
    let at = kept.map_or_else(|| i64::try_from(now).unwrap_or(i64::MAX), |kept| kept.at);
    let text = format!(
        r#"{{"computer":{},"at":{},"told":{}}}"#,
        serde_json::to_string(&asked.computer)?,
        at,
        serde_json::to_string(&told)?
    );
    save(root, text.as_bytes())?;
    Ok(Some(0))
}

/// The record of where the bots came from goes. As for `arrive`: `Some(0)`, or None where nothing was removed.
pub fn home(root: &File, only: Option<&HashSet<String>>) -> io::Result<Option<usize>> {
    let told: Vec<String> = match seen(root)? {
        Seen::Odd => return Ok(None),
        Seen::Absent | Seen::Kept(None) => Vec::new(),
        Seen::Kept(Some(kept)) => kept
            .told
            .into_iter()
            .filter(|one| only.is_none_or(|only| only.contains(one)))
            .collect(),
    };
    let wanted: HashSet<&str> = told.iter().map(String::as_str).collect();
    if hooks_name(root, &wanted)? {
        return Ok(None);
    }
    match unlinkat(root, FILE, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => {}
        Err(error) => return Err(error.into()),
    }
    Ok(Some(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn root() -> (tempfile::TempDir, File) {
        let dir = tempfile::tempdir().unwrap();
        let root = File::open(dir.path()).unwrap();
        (dir, root)
    }

    fn from(computer: &str, webhooks: &[&str]) -> Arrived {
        Arrived {
            computer: computer.into(),
            webhooks: webhooks.iter().map(|one| (*one).to_owned()).collect(),
        }
    }

    #[test]
    fn the_first_arrival_is_written_and_a_second_keeps_its_time() {
        let (dir, root) = root();
        assert_eq!(arrive(&root, &from("Mac", &[]), 100).unwrap(), Some(0));
        let first = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert_eq!(first, r#"{"computer":"Mac","at":100,"told":[]}"#);
        assert_eq!(arrive(&root, &from("Mini", &[]), 900).unwrap(), Some(0));
        assert_eq!(
            std::fs::read_to_string(dir.path().join(FILE)).unwrap(),
            r#"{"computer":"Mini","at":100,"told":[]}"#
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_webhook_that_would_be_told_is_refused_and_nothing_is_written_or_removed() {
        let (dir, root) = root();
        std::fs::write(
            dir.path().join("webhooks.json"),
            json!({"webhooks": [{"id": "hook-1"}]}).to_string(),
        )
        .unwrap();
        assert_eq!(arrive(&root, &from("Mac", &["hook-1"]), 1).unwrap(), None);
        assert!(!dir.path().join(FILE).exists());
        assert_eq!(
            arrive(&root, &from("Mac", &["hook-2"]), 1).unwrap(),
            Some(0)
        );
        std::fs::write(
            dir.path().join(FILE),
            r#"{"computer":"Mac","at":5,"told":["hook-1"]}"#,
        )
        .unwrap();
        assert_eq!(home(&root, None).unwrap(), None);
        assert!(dir.path().join(FILE).exists());
        assert_eq!(home(&root, Some(&HashSet::new())).unwrap(), Some(0));
        assert!(!dir.path().join(FILE).exists());
    }

    #[test]
    fn a_link_or_a_folder_in_its_place_is_refused() {
        let (dir, root) = root();
        std::fs::create_dir(dir.path().join(FILE)).unwrap();
        assert_eq!(arrive(&root, &from("Mac", &[]), 1).unwrap(), None);
        assert_eq!(home(&root, None).unwrap(), None);
    }
}
