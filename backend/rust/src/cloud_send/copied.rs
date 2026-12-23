//! `/api/cloud-send/copied`: where each bot a copy of another computer's bots brought came from, kept in
//! `cloud-copied.json` beside the other files of the data folder.

use rustix::fs::{AtFlags, Mode, OFlags, openat, renameat, unlinkat};
use serde_json::{Map, Value, json};
use std::fs::File;
use std::io::{self, Read, Write};

const FILE: &str = "cloud-copied.json";
const READ_MAX: usize = 16 * 1024 * 1024;
pub const BODY_MAX: usize = 512 * 1024;
const LISTED: usize = 10_000;

pub struct From {
    pub environment_id: String,
    pub label: String,
}

pub struct Copy {
    pub from: From,
    pub bots: Vec<String>,
    pub seen: Vec<String>,
}

fn id(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn ids(value: Option<&Value>) -> Option<Vec<String>> {
    let Some(value) = value else {
        return Some(Vec::new());
    };
    let list = value.as_array().filter(|list| list.len() <= LISTED)?;
    list.iter()
        .map(|one| one.as_str().filter(|text| id(text)).map(str::to_owned))
        .collect()
}

/// `{ v: 1, from: { environmentId, label }, bots, seen? }`; None when Node's schema refuses it.
pub fn copy(body: &Value) -> Option<Copy> {
    let object = body.as_object()?;
    (object.get("v")?.as_f64() == Some(1.0)).then_some(())?;
    let from = object.get("from")?.as_object()?;
    let environment_id = from.get("environmentId")?.as_str()?;
    let label = from.get("label")?.as_str()?;
    let valid = (1..=200).contains(&environment_id.len())
        && environment_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':'));
    if !valid || label.chars().count() > 120 {
        return None;
    }
    let bots = ids(Some(object.get("bots")?))?;
    Some(Copy {
        from: From {
            environment_id: environment_id.to_owned(),
            label: label.to_owned(),
        },
        bots,
        seen: ids(object.get("seen"))?,
    })
}

fn whole(value: &Value) -> bool {
    value
        .as_f64()
        .is_some_and(|number| number.fract() == 0.0 && number.abs() <= 9_007_199_254_740_991.0)
}

/// What is kept: each bot's sources. A file that cannot be read, or that has any entry out of shape, is nothing copied.
pub fn kept(root: &File) -> Map<String, Value> {
    let Ok(file) = openat(
        root,
        FILE,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) else {
        return Map::new();
    };
    let mut bytes = Vec::new();
    let mut file = File::from(file);
    if !file.metadata().is_ok_and(|meta| meta.is_file())
        || (&mut file)
            .take(READ_MAX as u64 + 1)
            .read_to_end(&mut bytes)
            .is_err()
        || bytes.len() > READ_MAX
    {
        return Map::new();
    }
    let Ok(Value::Object(top)) = crate::json_input::from_slice::<Value>(&bytes) else {
        return Map::new();
    };
    let Some(Value::Object(bots)) = top
        .get("bots")
        .filter(|_| top.get("v").and_then(Value::as_f64) == Some(1.0))
    else {
        return Map::new();
    };
    let shaped = bots.values().all(|sources| {
        sources.as_array().is_some_and(|sources| {
            sources.iter().all(|source| {
                source.as_object().is_some_and(|source| {
                    ["environmentId", "label"]
                        .iter()
                        .all(|key| source.get(*key).is_some_and(Value::is_string))
                        && ["first", "at"]
                            .iter()
                            .all(|key| source.get(*key).is_some_and(whole))
                })
            })
        })
    });
    if shaped {
        in_script_order(bots.clone())
    } else {
        Map::new()
    }
}

/// Records that a copy from that place brought these bots now; a bot copied from two places keeps both. `seen` are bots
/// this place had before, noted only when already known as that place's. The number of bots recorded.
pub fn record(root: &File, copy: &Copy, now: u64) -> io::Result<usize> {
    let mut all = kept(root);
    let mut recorded = 0;
    let mut note = |bot: &str, known: bool| {
        let mut sources = all
            .get(bot)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let held = sources
            .iter_mut()
            .find(|source| source["environmentId"] == copy.from.environment_id.as_str());
        if let Some(Value::Object(held)) = held {
            held.insert("label".into(), json!(copy.from.label));
            held.insert("at".into(), json!(now));
        } else if known {
            return;
        } else {
            sources.push(json!({"environmentId": copy.from.environment_id, "label": copy.from.label, "first": now, "at": now}));
        }
        all.insert(bot.to_owned(), Value::Array(sources));
        recorded += 1;
    };
    for bot in &copy.bots {
        note(bot, false);
    }
    for bot in &copy.seen {
        note(bot, true);
    }
    if recorded > 0 {
        let text = format!(
            "{}\n",
            serde_json::to_string_pretty(&json!({"v": 1, "bots": in_script_order(all)}))?
        );
        save(root, text.as_bytes())?;
    }
    Ok(recorded)
}

/// A JavaScript object lists the keys that are array indexes, smallest first, before the others in the order they came.
fn in_script_order(all: Map<String, Value>) -> Map<String, Value> {
    let index = |key: &str| {
        key.parse::<u32>()
            .ok()
            .filter(|number| *number != u32::MAX && number.to_string() == key)
    };
    let (mut numbered, others): (Vec<_>, Vec<_>) =
        all.into_iter().partition(|(key, _)| index(key).is_some());
    numbered.sort_by_key(|(key, _)| index(key));
    numbered.into_iter().chain(others).collect()
}

/// Whole or not at all: a staging file, written, flushed and renamed over the old one.
fn save(root: &File, bytes: &[u8]) -> io::Result<()> {
    let staging = format!("{FILE}.{}.{}.tmp", std::process::id(), uuid::Uuid::new_v4());
    let mut file = File::from(openat(
        root,
        staging.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o666),
    )?);
    let saved = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| Ok(renameat(root, staging.as_str(), root, FILE)?));
    if saved.is_err() {
        let _ = unlinkat(root, staging.as_str(), AtFlags::empty());
    }
    saved
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> (tempfile::TempDir, File) {
        let dir = tempfile::tempdir().unwrap();
        let root = File::open(dir.path()).unwrap();
        (dir, root)
    }

    fn from(label: &str) -> Copy {
        copy(&json!({"v": 1, "from": {"environmentId": "env-a", "label": label}, "bots": ["b1"], "seen": ["b2"]})).unwrap()
    }

    #[test]
    fn the_schema_takes_what_node_takes() {
        assert!(
            copy(&json!({"v": 1, "from": {"environmentId": "a.b:c-d", "label": ""}, "bots": []}))
                .is_some()
        );
        for refused in [
            json!({"v": 2, "from": {"environmentId": "a", "label": ""}, "bots": []}),
            json!({"v": 1, "from": {"environmentId": "a b", "label": ""}, "bots": []}),
            json!({"v": 1, "from": {"environmentId": "a", "label": ""}, "bots": ["a b"]}),
            json!({"v": 1, "from": {"environmentId": "a", "label": ""}}),
        ] {
            assert!(copy(&refused).is_none(), "{refused}");
        }
    }

    #[test]
    fn a_copy_is_noted_once_and_a_known_place_only_moves_its_time() {
        let (dir, root) = root();
        assert_eq!(record(&root, &from("Mac"), 100).unwrap(), 1);
        let kept_first = kept(&root);
        assert_eq!(kept_first["b1"][0]["first"], 100);
        assert!(kept_first.get("b2").is_none());
        assert_eq!(record(&root, &from("Mac"), 200).unwrap(), 1);
        let later = kept(&root);
        assert_eq!(
            (&later["b1"][0]["first"], &later["b1"][0]["at"]),
            (&json!(100), &json!(200))
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_file_that_cannot_be_read_is_nothing_and_a_link_is_not_followed() {
        let (dir, root) = root();
        std::fs::write(dir.path().join(FILE), "not json").unwrap();
        assert!(kept(&root).is_empty());
        std::fs::remove_file(dir.path().join(FILE)).unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(outside.path(), r#"{"v":1,"bots":{"x":[]}}"#).unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join(FILE)).unwrap();
        assert!(kept(&root).is_empty());
    }
}
