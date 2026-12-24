//! What a move keeps in memory between its requests: the bots a `scope` names, and the one computer that holds the
//! `lease`. Pinned Node (server/cloud-send-scope.ts, cloud-send-lease.ts) keeps both in memory too, so a restart forgets them.

use rustix::fs::{Mode, OFlags, openat};
use rustix::io::Errno;
use serde_json::Value;
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read};
use std::sync::{Arc, Mutex};

const READ_MAX: usize = 16 * 1024 * 1024;

const KEPT: usize = 8;
const SCOPE_BOTS: usize = 100_000;
const LEASE_MS: u64 = 10 * 60_000;
const LABEL_MAX: usize = 120;

pub const SCOPE_BODY_MAX: usize = 8 * 1024 * 1024;
pub const LEASE_BODY_MAX: usize = 4096;

fn id(text: &str, shortest: usize, longest: usize) -> bool {
    (shortest..=longest).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn one(value: Option<&Value>) -> bool {
    value.and_then(Value::as_f64) == Some(1.0)
}

/// `{ v: 1, bots }`: the bot ids, or None where Node's schema refuses the body.
pub fn scope_asked(body: &Value) -> Option<Vec<String>> {
    let object = body.as_object()?;
    one(object.get("v")).then_some(())?;
    let bots = object
        .get("bots")?
        .as_array()
        .filter(|bots| (1..=SCOPE_BOTS).contains(&bots.len()))?;
    bots.iter()
        .map(|bot| {
            bot.as_str()
                .filter(|bot| id(bot, 1, 128))
                .map(str::to_owned)
        })
        .collect()
}

pub enum Ask {
    Hold { holder: String, label: String },
    Release { holder: String },
}

/// `{ v: 1, holder, label?, release? }`; None where Node's schema refuses it. The label is trimmed as `trim()` does.
pub fn lease_asked(body: &Value) -> Option<Ask> {
    let object = body.as_object()?;
    one(object.get("v")).then_some(())?;
    let holder = object
        .get("holder")?
        .as_str()
        .filter(|holder| id(holder, 8, 128))?;
    let label = match object.get("label") {
        None => "",
        Some(label) => label
            .as_str()
            .filter(|label| label.chars().count() <= LABEL_MAX)?,
    };
    let release = match object.get("release") {
        None => false,
        Some(Value::Bool(true)) => true,
        Some(_) => return None,
    };
    let holder = holder.to_owned();
    Some(if release {
        Ask::Release { holder }
    } else {
        Ask::Hold {
            holder,
            label: super::audience::js_trim(label).to_owned(),
        }
    })
}

#[derive(Clone)]
pub struct Held {
    pub holder: String,
    pub label: String,
    pub until: u64,
}

pub enum Leased {
    Held { until: u64 },
    Busy(Held),
}

/// A file of the data folder, read whole without following a link: None when it is not there; Some(None) when it is a link,
/// a folder, a pipe or too large, which Node would read differently; else its bytes.
pub fn read_file(root: &File, name: &str) -> io::Result<Option<Option<Vec<u8>>>> {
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

fn mentions(value: &Value, wanted: &HashSet<&str>) -> bool {
    match value {
        Value::String(text) => wanted.contains(text.as_str()),
        Value::Array(list) => list.iter().any(|one| mentions(one, wanted)),
        Value::Object(map) => map
            .iter()
            .any(|(key, one)| wanted.contains(key.as_str()) || mentions(one, wanted)),
        _ => false,
    }
}

/// Whether any of these files of the data folder holds one of these ids as a word of its JSON, or cannot be read the way
/// Node reads it. A file that is not JSON names nothing, as Node's store takes it for empty.
pub fn files_name(root: &File, files: &[&str], wanted: &HashSet<&str>) -> io::Result<bool> {
    if wanted.is_empty() {
        return Ok(false);
    }
    for name in files {
        match read_file(root, name)? {
            None => {}
            Some(None) => return Ok(true),
            Some(Some(bytes))
                if crate::json_input::from_slice::<Value>(&bytes)
                    .is_ok_and(|parsed| mentions(&parsed, wanted)) =>
            {
                return Ok(true);
            }
            Some(Some(_)) => {}
        }
    }
    Ok(false)
}

#[derive(Default)]
pub struct Moves {
    scopes: Mutex<Vec<(String, Arc<HashSet<String>>)>>,
    lease: Mutex<Option<Held>>,
}

impl Moves {
    pub fn add_scope(&self, bots: Vec<String>) -> String {
        let token = uuid::Uuid::new_v4().to_string();
        let mut scopes = self.scopes.lock().expect("scope lock");
        scopes.push((token.clone(), Arc::new(bots.into_iter().collect())));
        while scopes.len() > KEPT {
            scopes.remove(0);
        }
        token
    }

    pub fn scope(&self, token: &str) -> Option<Arc<HashSet<String>>> {
        let scopes = self.scopes.lock().expect("scope lock");
        scopes
            .iter()
            .find(|(known, _)| known == token)
            .map(|(_, bots)| bots.clone())
    }

    pub fn release(&self, holder: &str) {
        let mut lease = self.lease.lock().expect("lease lock");
        if lease.as_ref().is_some_and(|held| held.holder == holder) {
            *lease = None;
        }
    }

    pub fn hold(&self, holder: &str, label: &str, now: u64) -> Leased {
        let mut lease = self.lease.lock().expect("lease lock");
        if let Some(held) = lease
            .as_ref()
            .filter(|held| held.holder != holder && held.until > now)
        {
            return Leased::Busy(held.clone());
        }
        let label = if label.is_empty() {
            lease
                .as_ref()
                .filter(|held| held.holder == holder)
                .map_or(String::new(), |held| held.label.clone())
        } else {
            label.to_owned()
        };
        let until = now + LEASE_MS;
        *lease = Some(Held {
            holder: holder.to_owned(),
            label,
            until,
        });
        Leased::Held { until }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_eight_scopes_are_kept_and_the_oldest_goes_first() {
        let moves = Moves::default();
        let tokens: Vec<String> = (0..9)
            .map(|n| moves.add_scope(vec![format!("b{n}")]))
            .collect();
        assert!(moves.scope(&tokens[0]).is_none());
        assert!(moves.scope(&tokens[1]).unwrap().contains("b1"));
        assert!(moves.scope("").is_none());
    }

    #[test]
    fn a_lease_is_one_computers_until_it_runs_out_or_is_let_go() {
        let moves = Moves::default();
        assert!(
            matches!(moves.hold("holder-one", "Mac", 100), Leased::Held { until } if until == 100 + LEASE_MS)
        );
        assert!(
            matches!(moves.hold("holder-two", "", 200), Leased::Busy(held) if held.label == "Mac")
        );
        moves.release("holder-two");
        assert!(matches!(moves.hold("holder-two", "", 300), Leased::Busy(_)));
        assert!(matches!(
            moves.hold("holder-one", "", 400),
            Leased::Held { .. }
        ));
        assert!(matches!(
            moves.hold("holder-two", "", 400 + LEASE_MS),
            Leased::Held { .. }
        ));
        moves.release("holder-one");
        assert!(
            matches!(moves.hold("holder-one", "", 400 + LEASE_MS), Leased::Busy(held) if held.label.is_empty())
        );
    }

    #[test]
    fn the_schemas_take_what_node_takes() {
        assert_eq!(
            scope_asked(&json!({"v": 1, "bots": ["a", "b-c"]}))
                .unwrap()
                .len(),
            2
        );
        for refused in [
            json!({"v": 1, "bots": []}),
            json!({"v": 2, "bots": ["a"]}),
            json!({"v": 1, "bots": ["a b"]}),
            json!({"bots": ["a"]}),
            json!([]),
        ] {
            assert!(scope_asked(&refused).is_none(), "{refused}");
        }
        assert!(
            matches!(lease_asked(&json!({"v": 1, "holder": "12345678", "label": "  Mac "})), Some(Ask::Hold { label, .. }) if label == "Mac")
        );
        assert!(matches!(
            lease_asked(&json!({"v": 1, "holder": "12345678", "release": true})),
            Some(Ask::Release { .. })
        ));
        for refused in [
            json!({"v": 1, "holder": "short"}),
            json!({"v": 1, "holder": "12345678", "release": false}),
            json!({"v": 1, "holder": "12345678", "label": null}),
        ] {
            assert!(lease_asked(&refused).is_none(), "{refused}");
        }
    }
}
