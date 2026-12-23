//! What the bot link takes in and keeps (pinned Node server/routes/bot-link.ts and server/bot-link/link-state.ts).
use crate::js_data::trim;
use serde_json::{Map, Value};
use url::Url;

pub mod frames;
pub mod spool;

pub const STATE_FILE: &str = "bot-link.json";
pub const ENDED_FILE: &str = "bot-link-ended.json";
pub const STATE_MAX_BYTES: usize = 16 * 1024 * 1024;
pub const ENDED_MAX_BYTES: usize = 64 * 1024;
const LINK_EXPIRES_MS: f64 = 30.0 * 24.0 * 60.0 * 60_000.0;
const ENDED_MAX: usize = 10;

struct Place {
    id: String,
    name: String,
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
        key: String,
    },
    Other {
        origin: String,
        key: String,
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
    pub computer_id: String,
    pub computer_name: String,
    pub name: String,
    pub kind: Option<String>,
}

#[derive(Debug, PartialEq)]
pub struct Ended {
    pub origin: String,
}

pub(crate) fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

fn js_space(ch: char) -> bool {
    (ch.is_whitespace() && ch != '\u{85}') || ch == '\u{feff}'
}

pub(crate) fn only(body: &Map<String, Value>, keys: &[&str]) -> bool {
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

pub(crate) fn name(raw: &str) -> Option<String> {
    (1..=120)
        .contains(&units(trim(raw)))
        .then(|| trim(raw).to_owned())
}

fn place(value: &Value) -> Option<Place> {
    let body = value
        .as_object()
        .filter(|body| only(body, &["id", "name"]))?;
    let id = text(body, "id").filter(|id| (1..=200).contains(&units(id)))?;
    Some(Place {
        id: id.to_owned(),
        name: name(text(body, "name")?)?,
    })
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

fn named(body: &Map<String, Value>) -> Option<String> {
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
            let cloud = place(body.get("cloud")?)?;
            Some(Switch::Cloud {
                origin: origin(body)?,
                key: peer_key(&cloud.id),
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
                key: peer_key(&peer.id),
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

pub struct Sync {
    pub fresh: bool,
    pub ack: u64,
    pub frames: Vec<Value>,
    pub wait: u64,
}

/// The body of `POST /api/bot-link/sync`: `{fresh?, ack, frames, wait}`, strict.
pub fn sync(body: &Value) -> Option<Sync> {
    let body = body
        .as_object()
        .filter(|b| only(b, &["fresh", "ack", "frames", "wait"]))?;
    let whole = |key: &str, most: f64| {
        body.get(key)
            .and_then(Value::as_f64)
            .filter(|n| *n >= 0.0 && n.fract() == 0.0 && *n <= most)
            .map(|n| n as u64)
    };
    if !body.get("fresh").is_none_or(Value::is_boolean) {
        return None;
    }
    let frames = body
        .get("frames")?
        .as_array()
        .filter(|f| f.len() <= 500)?
        .clone();
    Some(Sync {
        fresh: body.get("fresh") == Some(&Value::Bool(true)),
        ack: whole("ack", 9_007_199_254_740_991.0)?,
        frames,
        wait: whole("wait", 25_000.0)?,
    })
}

/// The body of `POST /api/bot-link/pair`.
pub fn pair(body: &Value) -> Option<Pair> {
    let body = body.as_object()?;
    if !only(body, &["computer", "name", "kind", "invite"]) {
        return None;
    }
    let computer = place(body.get("computer")?)?;
    let name = named(body)?;
    let kind = match body.get("kind") {
        None => None,
        Some(Value::String(kind)) if kind == "computer" || kind == "server" => Some(kind.clone()),
        Some(_) => return None,
    };
    let invite = match body.get("invite") {
        None => false,
        Some(Value::Bool(true)) => true,
        Some(_) => return None,
    };
    Some(Pair {
        has_kind: kind.is_some(),
        invite,
        computer_id: computer.id,
        computer_name: computer.name,
        name,
        kind,
    })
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

pub const PEERS_MAX: usize = 10;

pub fn peer_key(id: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(id.as_bytes())[..4]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub enum Read {
    /// No record, or one this place does not read as its link.
    Off,
    /// A record Node reads as a link that Rust does not serve yet (a place it asks, a link that lapsed).
    Unserved,
    /// This place's own record, as Node's schema reads it: unknown keys dropped, names trimmed.
    Link(Map<String, Value>),
}

pub(crate) fn obj(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

fn limited(value: &Value, most: usize) -> Option<Value> {
    (units(value.as_str()?) <= most).then(|| value.clone())
}

type Field<'a> = (&'a str, &'a dyn Fn(&Value) -> Option<Value>, bool);

fn pick(from: &Map<String, Value>, fields: &[Field]) -> Option<Map<String, Value>> {
    let mut out = Map::new();
    for (key, check, required) in fields {
        match from.get(*key) {
            Some(value) => {
                out.insert((*key).to_owned(), check(value)?);
            }
            None if *required => return None,
            None => {}
        }
    }
    Some(out)
}

fn text_value(value: &Value) -> Option<Value> {
    value.is_string().then(|| value.clone())
}

fn number_value(value: &Value) -> Option<Value> {
    value.is_number().then(|| value.clone())
}

fn bool_value(value: &Value) -> Option<Value> {
    value.is_boolean().then(|| value.clone())
}

fn one_of(value: &Value, names: &[&str]) -> Option<Value> {
    names.contains(&value.as_str()?).then(|| value.clone())
}

fn bot_id(value: &Value) -> Option<Value> {
    let id = value.as_str()?;
    ((1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'))
    .then(|| value.clone())
}

fn state_place(value: &Value) -> Option<Value> {
    let place = place(value)?;
    Some(serde_json::json!({"id": place.id, "name": place.name}))
}

pub(crate) fn linked_bot(value: &Value) -> Option<Value> {
    let bot = obj(value)?;
    let short = |most: usize| move |value: &Value| limited(value, most);
    let (title, description, model, tag) = (short(200), short(400), short(200), short(64));
    let name_value = |value: &Value| name(value.as_str()?).map(Value::String);
    let level = |value: &Value| one_of(value, &["ask", "edits", "auto", "full", "custom"]);
    pick(
        bot,
        &[
            ("id", &bot_id, true),
            ("name", &name_value, true),
            ("title", &title, false),
            ("description", &description, false),
            ("model", &model, false),
            ("level", &level, false),
            ("color", &tag, false),
            ("mascotBody", &tag, false),
            ("mascotFaceColor", &tag, false),
            ("mascotBodyColor", &tag, false),
            ("mascotMaterial", &tag, false),
            ("chief", &bool_value, false),
            ("threadId", &bot_id, false),
            ("paused", &bool_value, false),
        ],
    )
    .map(Value::Object)
}

fn state_peer(value: &Value) -> Option<Value> {
    let peer = obj(value)?;
    let bots = |value: &Value| {
        value
            .as_array()?
            .iter()
            .map(linked_bot)
            .collect::<Option<Vec<_>>>()
            .map(Value::Array)
    };
    let kind = |value: &Value| one_of(value, &["cloud", "server", "computer"]);
    let level = |value: &Value| {
        let n = value.as_f64()?;
        (n.fract() == 0.0 && n > 0.0).then(|| value.clone())
    };
    pick(
        peer,
        &[
            ("place", &state_place, true),
            ("bots", &bots, true),
            ("sessionId", &text_value, false),
            ("seenAt", &number_value, true),
            ("kind", &kind, false),
            ("level", &level, false),
        ],
    )
    .map(Value::Object)
}

fn record_of(value: &Value, each: impl Fn(&Value) -> Option<Value>) -> Option<Value> {
    let mut out = Map::new();
    for (key, one) in obj(value)? {
        out.insert(key.clone(), each(one)?);
    }
    Some(Value::Object(out))
}

fn thread(value: &Value) -> Option<Value> {
    pick(
        obj(value)?,
        &[("threadId", &text_value, true), ("at", &number_value, true)],
    )
    .map(Value::Object)
}

fn work(value: &Value) -> Option<Value> {
    let done = |value: &Value| {
        pick(
            obj(value)?,
            &[
                ("ok", &bool_value, true),
                ("outcome", &text_value, false),
                ("text", &text_value, false),
            ],
        )
        .map(Value::Object)
    };
    pick(
        obj(value)?,
        &[
            ("peer", &text_value, true),
            ("root", &text_value, true),
            ("from", &text_value, true),
            ("person", &text_value, false),
            ("at", &number_value, true),
            ("child", &text_value, false),
            ("done", &done, false),
            ("ackedAt", &number_value, false),
        ],
    )
    .map(Value::Object)
}

fn literal_true(value: &Value) -> Option<Value> {
    (value == &Value::Bool(true)).then(|| value.clone())
}

/// `bot-link.json` as this place reads it (Node's `stateSchema` and `readState`): a record that is not JSON, fails the
/// schema, is another place's, or names only this place, is no link. Anything else is this place's link.
pub fn read(bytes: &[u8], own: &str, now: u64) -> Read {
    let Ok(Value::Object(state)) = crate::json_input::from_slice::<Value>(bytes) else {
        return Read::Off;
    };
    let role = |value: &Value| one_of(value, &["dialer", "acceptor"]);
    let version = |value: &Value| (value.as_u64() == Some(2)).then(|| value.clone());
    let peers = |value: &Value| record_of(value, state_peer);
    let threads = |value: &Value| record_of(value, thread);
    let works = |value: &Value| record_of(value, work);
    let links = |value: &Value| {
        record_of(value, |link| {
            let link = obj(link)?;
            let mut known = state_peer(&Value::Object(
                link.iter()
                    .filter(|(key, _)| {
                        ![
                            "role",
                            "origin",
                            "token",
                            "account",
                            "sleeps",
                            "via",
                            "dialed",
                            "environmentId",
                        ]
                        .contains(&key.as_str())
                    })
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
            ))?;
            let own_link = pick(
                link,
                &[
                    ("role", &role, true),
                    ("origin", &text_value, false),
                    ("token", &text_value, false),
                    ("account", &text_value, false),
                    ("sleeps", &bool_value, false),
                    (
                        "via",
                        &|v: &Value| (v == "tunnel").then(|| v.clone()),
                        false,
                    ),
                    ("dialed", &literal_true, false),
                    ("environmentId", &text_value, true),
                ],
            )?;
            link.get("kind")?;
            known.as_object_mut()?.extend(own_link);
            Some(known)
        })
    };
    let Some(mut clean) = pick(
        &state,
        &[
            ("v", &version, true),
            ("role", &role, true),
            ("self", &state_place, true),
            ("origin", &text_value, false),
            ("token", &text_value, false),
            ("account", &text_value, false),
            ("sleeps", &bool_value, false),
            ("dialed", &literal_true, false),
            ("peers", &peers, true),
            ("threads", &threads, true),
            ("work", &works, true),
            ("links", &links, false),
        ],
    ) else {
        return Read::Off;
    };
    if clean["self"]["id"] != own {
        return Read::Off;
    }
    let peers = clean["peers"].as_object().cloned().unwrap_or_default();
    let itself = peers
        .values()
        .filter(|peer| peer["place"]["id"] == own)
        .count();
    if itself > 0 {
        return if itself == peers.len() {
            Read::Off
        } else {
            Read::Unserved
        };
    }
    let lapsed = peers.values().any(|peer| {
        peer["seenAt"]
            .as_f64()
            .is_none_or(|at| now as f64 - at > LINK_EXPIRES_MS)
    });
    let dials = clean["role"] != "acceptor" || clean.contains_key("links");
    let running = clean["work"]
        .as_object()
        .is_some_and(|work| work.values().any(|row| row.get("done").is_none()));
    if dials || lapsed || running {
        return Read::Unserved;
    }
    clean.remove("links");
    Read::Link(clean)
}

/// A JavaScript object's own keys: array indexes first, ascending, then the rest as they were added.
fn js_entries(map: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let index = |key: &str| {
        key.parse::<u32>()
            .ok()
            .filter(|n| *n != u32::MAX && n.to_string() == key)
    };
    let mut indexed: Vec<_> = map
        .iter()
        .filter_map(|(k, v)| index(k).map(|n| (n, k, v)))
        .collect();
    indexed.sort_by_key(|(n, ..)| *n);
    indexed
        .into_iter()
        .map(|(_, k, v)| (k, v))
        .chain(map.iter().filter(|(k, _)| index(k).is_none()))
        .collect()
}

pub fn status(state: &Map<String, Value>, online: &dyn Fn(&str) -> bool) -> Value {
    let empty = Map::new();
    let peers = js_entries(state["peers"].as_object().unwrap_or(&empty));
    let bots = |peer: &Value| peer["bots"].as_array().map_or(0, Vec::len);
    serde_json::json!({
        "on": true,
        "role": "acceptor",
        "online": peers.iter().any(|(key, _)| online(key)),
        "self": state["self"],
        "peers": peers.iter().map(|(key, peer)| serde_json::json!({
            "id": peer["place"]["id"], "name": peer["place"]["name"], "online": online(key), "bots": bots(peer)
        })).collect::<Vec<_>>(),
        "links": peers.iter().map(|(key, peer)| serde_json::json!({
            "key": key, "role": "acceptor", "kind": peer.get("kind").unwrap_or(&Value::from("computer")),
            "environmentId": peer["place"]["id"], "name": peer["place"]["name"], "online": online(key),
            "bots": bots(peer), "seenAt": peer["seenAt"]
        })).collect::<Vec<_>>(),
        "bots": peers.iter().map(|(_, peer)| bots(peer)).sum::<usize>(),
        "waiting": 0,
    })
}

/// Every bot of every linked place, as `GET /api/bot-link/bots` lists them: names and looks only.
pub fn bots(state: &Map<String, Value>, online: &dyn Fn(&str) -> bool) -> Vec<Value> {
    let empty = Map::new();
    let mut listed = Vec::new();
    for (key, peer) in js_entries(state["peers"].as_object().unwrap_or(&empty)) {
        let kind = peer.get("kind").cloned().unwrap_or(Value::from("computer"));
        for bot in peer["bots"].as_array().into_iter().flatten() {
            let mut one = Map::new();
            one.insert(
                "id".into(),
                Value::from(format!("link-{key}-{}", bot["id"].as_str().unwrap_or(""))),
            );
            one.insert("home".into(), serde_json::json!({
                "id": peer["place"]["id"], "key": key, "kind": kind, "name": peer["place"]["name"], "online": online(key)
            }));
            one.insert("botId".into(), bot["id"].clone());
            one.insert("name".into(), bot["name"].clone());
            for field in [
                "title",
                "color",
                "mascotBody",
                "mascotFaceColor",
                "mascotBodyColor",
                "mascotMaterial",
            ] {
                if let Some(text) = bot
                    .get(field)
                    .filter(|text| text.as_str().is_some_and(|text| !text.is_empty()))
                {
                    one.insert(field.into(), text.clone());
                }
            }
            if bot.get("chief") == Some(&Value::Bool(true)) {
                one.insert("chiefOfStaff".into(), Value::Bool(true));
            }
            if let Some(thread) = bot
                .get("threadId")
                .filter(|text| text.as_str().is_some_and(|text| !text.is_empty()))
            {
                one.insert("threadId".into(), thread.clone());
            }
            listed.push(Value::Object(one));
        }
    }
    listed
}

/// The key of the place whose link this session is.
pub fn peer_of_session(state: &Map<String, Value>, session: &str) -> Option<String> {
    state["peers"]
        .as_object()?
        .iter()
        .find(|(_, peer)| peer["sessionId"] == session)
        .map(|(key, _)| key.clone())
}

pub enum Paired {
    Full,
    Done {
        state: Map<String, Value>,
        replaced: Option<String>,
    },
}

/// Node's `link.pair`: one more place that asks this one, with the sign-in it uses.
pub fn link_pair(
    state: Option<&Map<String, Value>>,
    me: (&str, &str),
    session: &str,
    computer: (&str, &str),
    kind: Option<&str>,
    now: u64,
) -> Paired {
    let key = peer_key(computer.0);
    let mut state = state.cloned().unwrap_or_else(|| {
        serde_json::json!({
            "v": 2, "role": "acceptor", "self": {"id": me.0, "name": me.1},
            "peers": {}, "threads": {}, "work": {}
        })
        .as_object()
        .cloned()
        .unwrap_or_default()
    });
    let Some(peers) = state.get_mut("peers").and_then(Value::as_object_mut) else {
        return Paired::Full;
    };
    let known = peers.get(&key).cloned();
    if known.is_none() && peers.len() >= PEERS_MAX {
        return Paired::Full;
    }
    let replaced = known
        .as_ref()
        .and_then(|peer| peer["sessionId"].as_str().map(str::to_owned));
    let bots = match &known {
        Some(peer) if peer["place"]["id"] == computer.0 => peer["bots"].clone(),
        _ => Value::Array(Vec::new()),
    };
    let mut peer = Map::new();
    peer.insert(
        "place".into(),
        serde_json::json!({"id": computer.0, "name": computer.1}),
    );
    peer.insert("bots".into(), bots);
    peer.insert("sessionId".into(), Value::from(session));
    peer.insert("seenAt".into(), Value::from(now));
    if let Some(kind) = kind.filter(|kind| *kind != "computer") {
        peer.insert("kind".into(), Value::from(kind));
    }
    peers.insert(key, Value::Object(peer));
    state.insert("self".into(), serde_json::json!({"id": me.0, "name": me.1}));
    Paired::Done { state, replaced }
}

/// Node's `link.unpair`: one place that asks this one (or all of them) is unlinked, and its sign-ins end. The record goes
/// with the last one.
pub fn unpair(
    state: &Map<String, Value>,
    wanted: Option<&str>,
) -> (Option<Map<String, Value>>, Vec<String>) {
    let mut state = state.clone();
    let mut ended = Vec::new();
    if let Some(peers) = state.get_mut("peers").and_then(Value::as_object_mut) {
        let gone: Vec<String> = peers
            .keys()
            .filter(|key| wanted.is_none_or(|wanted| wanted == key.as_str()))
            .cloned()
            .collect();
        for key in gone {
            if let Some(session) = peers
                .remove(&key)
                .and_then(|peer| peer["sessionId"].as_str().map(str::to_owned))
            {
                ended.push(session);
            }
        }
        if peers.is_empty() {
            return (None, ended);
        }
    }
    (Some(state), ended)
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
    fn a_record_is_read_by_node_s_schema() {
        let mine = json!({"v": 2, "role": "acceptor", "self": {"id": "me", "name": "Desk"}, "peers": {}, "threads": {}, "work": {}});
        let bytes = mine.to_string().into_bytes();
        assert!(matches!(read(&bytes, "me", 0), Read::Link(_)));
        assert!(matches!(read(&bytes, "you", 0), Read::Off));
        assert!(matches!(read(b"{", "me", 0), Read::Off));
        assert!(matches!(read(br#"{"v":1}"#, "me", 0), Read::Off));
        let strange = json!({"v": 2, "role": "acceptor", "self": {"id": "me", "name": "Desk"}, "peers": {"0a1b2c3d": {"place": {"id": "x", "name": "X"}}}, "threads": {}, "work": {}});
        assert!(matches!(
            read(strange.to_string().as_bytes(), "me", 0),
            Read::Off
        ));
    }

    #[test]
    fn pairing_and_unpairing_keep_one_record() {
        let Paired::Done { state, replaced } =
            link_pair(None, ("me", "Desk"), "s1", ("c1", "Laptop"), None, 5)
        else {
            panic!()
        };
        assert_eq!(replaced, None);
        let key = peer_key("c1");
        assert_eq!(peer_of_session(&state, "s1"), Some(key));
        let (rest, ended) = unpair(&state, Some(&peer_key("other")));
        assert!(rest.is_some() && ended.is_empty());
        let (rest, ended) = unpair(&state, Some(&peer_key("c1")));
        assert!(rest.is_none() && ended == ["s1"]);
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
