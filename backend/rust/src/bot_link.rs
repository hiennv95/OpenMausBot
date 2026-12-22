//! What the bot link takes in and keeps (pinned Node server/routes/bot-link.ts and server/bot-link/link-state.ts).
use crate::js_data::trim;
use serde_json::{Map, Value};
use url::Url;

pub const STATE_FILE: &str = "bot-link.json";
pub const ENDED_FILE: &str = "bot-link-ended.json";
pub const STATE_MAX_BYTES: usize = 16 * 1024 * 1024;
pub const ENDED_MAX_BYTES: usize = 64 * 1024;
const LINK_EXPIRES_MS: f64 = 30.0 * 24.0 * 60.0 * 60_000.0;
const ENDED_MAX: usize = 10;

struct Place {
    id: String,
}

#[derive(Debug, PartialEq)]
pub enum Word {
    Asleep,
    Awake,
}

#[derive(Debug, PartialEq)]
pub enum Switch {
    Cloud {
        origin: String,
    },
    Other {
        origin: String,
        place_matches: bool,
        via: bool,
    },
    Off,
    Tunnel,
    Word {
        word: Word,
        origin: String,
        heard: bool,
    },
}

#[derive(Debug, PartialEq)]
pub struct Pair {
    pub has_kind: bool,
    pub invite: bool,
}

#[derive(Debug, PartialEq)]
pub struct Ended {
    pub origin: String,
}

#[derive(Debug, PartialEq)]
pub enum Record {
    Off,
    Linked,
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

fn js_space(ch: char) -> bool {
    (ch.is_whitespace() && ch != '\u{85}') || ch == '\u{feff}'
}

fn only(body: &Map<String, Value>, keys: &[&str]) -> bool {
    body.keys().all(|key| keys.contains(&key.as_str()))
}

fn text<'a>(body: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    body.get(key)?.as_str()
}

fn hex8(text: &str) -> bool {
    text.len() == 8
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn name(raw: &str) -> Option<()> {
    (1..=120).contains(&units(trim(raw))).then_some(())
}

fn place(value: &Value) -> Option<Place> {
    let body = value
        .as_object()
        .filter(|body| only(body, &["id", "name"]))?;
    let id = text(body, "id").filter(|id| (1..=200).contains(&units(id)))?;
    name(text(body, "name")?)?;
    Some(Place { id: id.to_owned() })
}

fn origin(body: &Map<String, Value>) -> Option<String> {
    let origin = text(body, "origin")?;
    let rest = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))?;
    (units(origin) <= 300 && !rest.is_empty() && !rest.chars().any(|ch| ch == '/' || js_space(ch)))
        .then(|| origin.to_owned())
}

fn token(body: &Map<String, Value>) -> Option<()> {
    (16..=512)
        .contains(&units(text(body, "token")?))
        .then_some(())
}

fn named(body: &Map<String, Value>) -> Option<()> {
    name(text(body, "name")?)
}

/// The body of `PUT /api/bot-link`: one of Node's five strict shapes, or nothing.
pub fn switch(body: &Value) -> Option<Switch> {
    let body = body.as_object()?;
    match body.get("on") {
        Some(Value::Bool(true)) if body.contains_key("cloud") => {
            if !only(body, &["on", "origin", "token", "name", "cloud", "account"]) {
                return None;
            }
            if let Some(account) = body.get("account")
                && account.as_str().is_none_or(|text| units(text) > 200)
            {
                return None;
            }
            token(body)?;
            named(body)?;
            place(body.get("cloud")?)?;
            Some(Switch::Cloud {
                origin: origin(body)?,
            })
        }
        Some(Value::Bool(true)) => {
            if !only(
                body,
                &[
                    "on",
                    "kind",
                    "origin",
                    "token",
                    "name",
                    "peer",
                    "environmentId",
                    "via",
                ],
            ) || !matches!(text(body, "kind"), Some("server" | "computer"))
                || body.get("via").is_some_and(|via| via != "tunnel")
            {
                return None;
            }
            token(body)?;
            named(body)?;
            let environment_id =
                text(body, "environmentId").filter(|id| (1..=200).contains(&units(id)))?;
            let peer = place(body.get("peer")?)?;
            Some(Switch::Other {
                origin: origin(body)?,
                place_matches: peer.id == environment_id,
                via: body.contains_key("via"),
            })
        }
        Some(Value::Bool(false)) => {
            if !only(body, &["on", "peer"]) {
                return None;
            }
            match body.get("peer") {
                None => {}
                Some(Value::String(peer))
                    if peer == "cloud" || hex8(peer.strip_prefix('s').unwrap_or(peer)) => {}
                Some(_) => return None,
            }
            Some(Switch::Off)
        }
        Some(_) => None,
        None if body.contains_key("tunnel") => {
            let peer = text(body, "peer")?;
            (only(body, &["tunnel", "peer"])
                && matches!(text(body, "tunnel"), Some("up" | "down"))
                && hex8(peer.strip_prefix('s').unwrap_or(peer)))
            .then_some(Switch::Tunnel)
        }
        None => {
            let word = match text(body, "cloud")? {
                "asleep" => Word::Asleep,
                "awake" => Word::Awake,
                _ => return None,
            };
            if !only(body, &["cloud", "origin", "heardAt"]) {
                return None;
            }
            if let Some(heard) = body.get("heardAt")
                && !heard
                    .as_f64()
                    .is_some_and(|at| at >= 0.0 && at.fract() == 0.0)
            {
                return None;
            }
            Some(Switch::Word {
                word,
                origin: origin(body)?,
                heard: body.contains_key("heardAt"),
            })
        }
    }
}

/// The body of `POST /api/bot-link/pair`.
pub fn pair(body: &Value) -> Option<Pair> {
    let body = body.as_object()?;
    if !only(body, &["computer", "name", "kind", "invite"]) {
        return None;
    }
    place(body.get("computer")?)?;
    named(body)?;
    let has_kind = match body.get("kind") {
        None => false,
        Some(Value::String(kind)) if kind == "computer" || kind == "server" => true,
        Some(_) => return None,
    };
    let invite = match body.get("invite") {
        None => false,
        Some(Value::Bool(true)) => true,
        Some(_) => return None,
    };
    Some(Pair { has_kind, invite })
}

fn loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

/// Node's `cloudOriginAllowed`: https, or plain http on this machine.
pub fn cloud_origin_allowed(origin: &str) -> bool {
    Url::parse(origin).is_ok_and(|url| {
        url.scheme() == "https" || (url.scheme() == "http" && url.host_str().is_some_and(loopback))
    })
}

/// Node's `linkOriginAllowed`: also plain http where the network keeps the sign-in private (a tailnet).
pub fn link_origin_allowed(origin: &str) -> bool {
    if cloud_origin_allowed(origin) {
        return true;
    }
    let Ok(url) = Url::parse(origin) else {
        return false;
    };
    if url.scheme() != "http" {
        return false;
    }
    let host = url.host_str().unwrap_or_default().to_lowercase();
    if host.ends_with(".ts.net") {
        return true;
    }
    let parts: Vec<&str> = host.split('.').collect();
    parts.len() == 4
        && parts.iter().all(|part| {
            (1..=3).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit())
        })
        && parts
            .iter()
            .all(|part| part.parse::<u16>().is_ok_and(|part| part <= 255))
        && parts[0] == "100"
        && parts[1]
            .parse::<u8>()
            .is_ok_and(|second| (64..=127).contains(&second))
}

/// `bot-link-ended.json`: at most ten links that ended while their Cloud could not be told, each still within the link's
/// term. A file that is not exactly that reads as none.
pub fn ended(bytes: &[u8], now: u64) -> Vec<Ended> {
    let Ok(Value::Array(entries)) = crate::json_input::from_slice::<Value>(bytes) else {
        return Vec::new();
    };
    if entries.len() > ENDED_MAX {
        return Vec::new();
    }
    let mut kept = Vec::new();
    for entry in &entries {
        let Some(entry) = entry.as_object() else {
            return Vec::new();
        };
        let (Some(origin), Some(_), Some(at)) = (
            text(entry, "origin"),
            text(entry, "token"),
            entry.get("at").and_then(Value::as_f64),
        ) else {
            return Vec::new();
        };
        if now as f64 - at <= LINK_EXPIRES_MS {
            kept.push(Ended {
                origin: origin.to_owned(),
            });
        }
    }
    kept
}

/// `bot-link.json` as this place reads it: a record that is not valid JSON, not version 2, or another place's, is no link.
/// One that may be this place's own counts as a link, and is never touched.
pub fn record(bytes: &[u8], own: &str) -> Record {
    let Ok(Value::Object(state)) = crate::json_input::from_slice::<Value>(bytes) else {
        return Record::Off;
    };
    let ours = state.get("v").and_then(Value::as_u64) == Some(2)
        && matches!(text(&state, "role"), Some("dialer" | "acceptor"))
        && state
            .get("self")
            .and_then(Value::as_object)
            .and_then(|place| text(place, "id"))
            == Some(own)
        && ["peers", "threads", "work"]
            .iter()
            .all(|key| state.get(*key).is_some_and(Value::is_object));
    if ours { Record::Linked } else { Record::Off }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_switch_is_one_strict_shape() {
        let place = json!({"id": "cloud-1", "name": " Cloud "});
        let cloud = json!({"on": true, "origin": "https://cloud.test", "token": "t".repeat(16), "name": "Desk", "cloud": place});
        assert!(matches!(switch(&cloud), Some(Switch::Cloud { .. })));
        let mut extra = cloud.clone();
        extra["more"] = json!(1);
        assert_eq!(switch(&extra), None);
        assert_eq!(switch(&json!({"on": false, "peer": "nothex00"})), None);
        assert!(switch(&json!({"on": false, "peer": "s0a1b2c3d"})).is_some());
        assert_eq!(
            switch(&json!({"cloud": "awake", "origin": "https://x.test/p"})),
            None
        );
        assert_eq!(
            switch(&json!({"cloud": "awake", "origin": "https://x.test", "heardAt": 1.5})),
            None
        );
    }

    #[test]
    fn origins_follow_the_network() {
        assert!(cloud_origin_allowed("http://127.0.0.1:9"));
        assert!(!cloud_origin_allowed("http://cloud.test"));
        assert!(link_origin_allowed("http://100.64.0.1:3000"));
        assert!(link_origin_allowed("http://box.tail1234.ts.net"));
        assert!(!link_origin_allowed("http://100.128.0.1"));
    }

    #[test]
    fn a_record_that_is_not_this_place_s_is_no_link() {
        let mine = json!({"v": 2, "role": "acceptor", "self": {"id": "me", "name": "Desk"}, "peers": {}, "threads": {}, "work": {}});
        let bytes = mine.to_string().into_bytes();
        assert_eq!(record(&bytes, "me"), Record::Linked);
        assert_eq!(record(&bytes, "you"), Record::Off);
        assert_eq!(record(b"{", "me"), Record::Off);
        assert_eq!(record(br#"{"v":1}"#, "me"), Record::Off);
    }

    #[test]
    fn ended_links_are_ten_at_most_and_expire() {
        let now = 40 * 24 * 60 * 60_000_u64;
        let fresh = json!({"origin": "https://a.test", "token": "t", "at": now - 1});
        let old = json!({"origin": "https://b.test", "token": "t", "at": 1});
        assert_eq!(
            ended(json!([fresh, old]).to_string().as_bytes(), now).len(),
            1
        );
        assert!(ended(json!(vec![fresh.clone(); 11]).to_string().as_bytes(), now).is_empty());
        assert!(ended(json!([fresh, {"origin": 1}]).to_string().as_bytes(), now).is_empty());
    }
}
