//! `POST /api/cloud-send/arrived` and `/home`: `moved-from.json`, where My Cloud keeps which computer its bots came from and
//! which webhooks it told their bots about. Pinned Node reads and writes the same file (server/cloud-send-arrived.ts).
//!
//! A webhook that moved is told in its bot's chat. When a webhook file names an id a request is about and the hooks cannot
//! be read here as Node reads them, the request is refused whole, and nothing is written or removed.

use rustix::fs::{AtFlags, Mode, OFlags, fchmod, openat, renameat, unlinkat};
use rustix::io::Errno;
use serde_json::Value;
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Write};

const FILE: &str = "moved-from.json";
const HOOKS: [&str; 2] = ["webhooks.json", "webhooks-events.json"];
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
    pub place: Option<String>,
    pub webhooks: Vec<String>,
}

/// `{ v: 1, computer, webhooks, place? }`; None where Node's schema refuses it.
pub fn arrived_asked(body: &Value) -> Option<Arrived> {
    let object = body.as_object()?;
    (object.get("v")?.as_f64() == Some(1.0)).then_some(())?;
    let place = match object.get("place") {
        Some(place) => Some(trimmed(place)?),
        None => None,
    };
    Some(Arrived {
        place,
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

/// A webhook as the line about it names it, and its bot's own chat.
#[derive(Clone)]
pub struct Hook {
    pub id: String,
    pub name: String,
    pub thread: String,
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

fn seen(root: &File) -> io::Result<Seen> {
    let Some(read) = super::moves::read_file(root, FILE)? else {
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

fn hooks_name(root: &File, wanted: &HashSet<&str>) -> io::Result<bool> {
    super::moves::files_name(root, &HOOKS, wanted)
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

/// The hooks to tell about, each recorded as told before the caller says it. `hooks`: None where the lines cannot be
/// written here. None: nothing was written.
pub fn arrive(
    root: &File,
    asked: &Arrived,
    now: u64,
    hooks: Option<&[Hook]>,
) -> io::Result<Option<Vec<Hook>>> {
    let kept = match seen(root)? {
        Seen::Odd => return Ok(None),
        Seen::Absent => None,
        Seen::Kept(record) => record,
    };
    if hooks.is_none() {
        let wanted: HashSet<&str> = asked.webhooks.iter().map(String::as_str).collect();
        if hooks_name(root, &wanted)? {
            return Ok(None);
        }
    }
    let mut told: Vec<String> = Vec::new();
    for one in kept.as_ref().map_or(&[][..], |kept| &kept.told[..]) {
        if !told.contains(one) {
            told.push(one.clone());
        }
    }
    let telling: Vec<Hook> = asked
        .webhooks
        .iter()
        .filter(|id| !told.contains(id))
        .filter_map(|id| hooks.unwrap_or_default().iter().find(|hook| hook.id == *id))
        .cloned()
        .collect();
    for hook in &telling {
        if !told.contains(&hook.id) {
            told.push(hook.id.clone());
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
    Ok(Some(telling))
}

/// The record of where the bots came from goes; the hooks to tell are home again. As for `arrive`.
pub fn home(
    root: &File,
    only: Option<&HashSet<String>>,
    hooks: Option<&[Hook]>,
) -> io::Result<Option<Vec<Hook>>> {
    let told: Vec<String> = match seen(root)? {
        Seen::Odd => return Ok(None),
        Seen::Absent | Seen::Kept(None) => Vec::new(),
        Seen::Kept(Some(kept)) => kept
            .told
            .into_iter()
            .filter(|one| only.is_none_or(|only| only.contains(one)))
            .collect(),
    };
    if hooks.is_none() {
        let wanted: HashSet<&str> = told.iter().map(String::as_str).collect();
        if hooks_name(root, &wanted)? {
            return Ok(None);
        }
    }
    let telling = told
        .iter()
        .filter_map(|id| hooks.unwrap_or_default().iter().find(|hook| hook.id == *id))
        .cloned()
        .collect();
    match unlinkat(root, FILE, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => {}
        Err(error) => return Err(error.into()),
    }
    Ok(Some(telling))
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
            place: None,
            webhooks: webhooks.iter().map(|one| (*one).to_owned()).collect(),
        }
    }

    #[test]
    fn the_first_arrival_is_written_and_a_second_keeps_its_time() {
        let (dir, root) = root();
        assert!(
            arrive(&root, &from("Mac", &[]), 100, None)
                .unwrap()
                .is_some()
        );
        let first = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert_eq!(first, r#"{"computer":"Mac","at":100,"told":[]}"#);
        assert!(
            arrive(&root, &from("Mini", &[]), 900, None)
                .unwrap()
                .is_some()
        );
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
        assert!(
            arrive(&root, &from("Mac", &["hook-1"]), 1, None)
                .unwrap()
                .is_none()
        );
        assert!(!dir.path().join(FILE).exists());
        assert!(
            arrive(&root, &from("Mac", &["hook-2"]), 1, None)
                .unwrap()
                .is_some()
        );
        std::fs::write(
            dir.path().join(FILE),
            r#"{"computer":"Mac","at":5,"told":["hook-1"]}"#,
        )
        .unwrap();
        assert!(home(&root, None, None).unwrap().is_none());
        assert!(dir.path().join(FILE).exists());
        assert!(home(&root, Some(&HashSet::new()), None).unwrap().is_some());
        assert!(!dir.path().join(FILE).exists());
    }

    #[test]
    fn a_hook_is_recorded_as_told_once_and_told_home_once() {
        let (dir, root) = root();
        let hooks = [Hook {
            id: "hook-1".into(),
            name: "Orders".into(),
            thread: "t".into(),
        }];
        let asked = from("Mac", &["hook-1", "gone"]);
        let told = arrive(&root, &asked, 1, Some(&hooks)).unwrap().unwrap();
        assert_eq!(told.len(), 1);
        assert_eq!(
            std::fs::read_to_string(dir.path().join(FILE)).unwrap(),
            r#"{"computer":"Mac","at":1,"told":["hook-1"]}"#
        );
        assert!(
            arrive(&root, &asked, 2, Some(&hooks))
                .unwrap()
                .unwrap()
                .is_empty()
        );
        assert_eq!(home(&root, None, Some(&hooks)).unwrap().unwrap().len(), 1);
        assert!(!dir.path().join(FILE).exists());
    }

    #[test]
    fn a_link_or_a_folder_in_its_place_is_refused() {
        let (dir, root) = root();
        std::fs::create_dir(dir.path().join(FILE)).unwrap();
        assert!(arrive(&root, &from("Mac", &[]), 1, None).unwrap().is_none());
        assert!(home(&root, None, None).unwrap().is_none());
    }
}
