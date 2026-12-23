//! The frames a place that asks this one sends, and what this place does with each (pinned Node server/bot-link/protocol.ts
//! `frameSchema`, link.ts `take`, `accept`, `sessionStarted`, link-peers.ts `prune`). This place runs no work for another
//! place yet: a hand-off is answered with a refused result, as Node answers one for a bot it will not run.
use super::{linked_bot, name, obj, only, units};
use serde_json::{Map, Value, json};

const STOPPED: &str = "Coordinated work was stopped";
const GONE: &str = "The result is no longer kept.";
pub const REFUSED: &str =
    "This server does not run work for the person's other places yet, so it was not started.";
const KEEP_ACKED_MS: u64 = 7 * 86_400_000;
const KEEP_RESULTS_MS: u64 = 30 * 86_400_000;
const KEEP_THREADS_MS: u64 = 30 * 86_400_000;
const PEER_RECORDS_MAX: usize = 1_000;

/// One file a hand-off names: its bytes cross apart, and are taken only at exactly this size.
#[derive(Clone)]
pub struct FileMeta {
    pub name: String,
    pub mime: String,
    pub image: bool,
    pub bytes: u64,
}

#[derive(Clone)]
pub struct Handoff {
    pub id: String,
    pub to: String,
    pub from_bot: String,
    pub from_name: String,
    pub from_thread: String,
    pub thread: String,
    pub text: String,
    pub mode: String,
    pub origin: String,
    pub quote: Option<String>,
    pub person: Option<String>,
    pub done_when: Option<String>,
    pub files: Vec<FileMeta>,
}

pub enum Frame {
    Hello { place: Value, bots: Vec<Value> },
    Handoff(Box<Handoff>),
    Result { id: String },
    Done { id: String },
    Cancel { id: String },
    Bye,
}

fn text(body: &Map<String, Value>, key: &str, most: usize) -> Option<String> {
    let value = body.get(key)?.as_str()?;
    (units(value) <= most).then(|| value.to_owned())
}

fn id(body: &Map<String, Value>, key: &str) -> Option<String> {
    let value = text(body, key, 200)?;
    (!value.is_empty()).then_some(value)
}

fn optional(body: &Map<String, Value>, key: &str, most: usize) -> Option<Option<String>> {
    match body.get(key) {
        None => Some(None),
        Some(_) => text(body, key, most).map(Some),
    }
}

fn one_of(body: &Map<String, Value>, key: &str, names: &[&str]) -> Option<String> {
    let value = body.get(key)?.as_str()?;
    names.contains(&value).then(|| value.to_owned())
}

fn files(body: &Map<String, Value>) -> Option<Vec<FileMeta>> {
    let Some(files) = body.get("files") else {
        return Some(Vec::new());
    };
    let files = files.as_array().filter(|files| files.len() <= 20)?;
    let mut metas = Vec::new();
    for file in files {
        let file = obj(file).filter(|file| only(file, &["name", "mime", "kind", "bytes"]))?;
        let name = text(file, "name", 255).filter(|label| !label.is_empty())?;
        let mime = text(file, "mime", 200)?;
        let kind = one_of(file, "kind", &["image", "file"])?;
        let bytes = file.get("bytes")?.as_f64()?;
        (bytes >= 0.0 && bytes.fract() == 0.0).then_some(())?;
        metas.push(FileMeta {
            name,
            mime,
            image: kind == "image",
            bytes: bytes as u64,
        });
    }
    Some(metas)
}

pub fn frame(value: &Value) -> Option<Frame> {
    let body = obj(value)?;
    let kind = body.get("t")?.as_str()?;
    match kind {
        "hello" => {
            let body = Some(body).filter(|body| only(body, &["t", "place", "bots"]))?;
            let place =
                obj(body.get("place")?).filter(|place| only(place, &["id", "name", "kind"]))?;
            if place.contains_key("kind") {
                one_of(place, "kind", &["cloud", "server", "computer"])?;
            }
            let place =
                json!({"id": id(place, "id")?, "name": name(place.get("name")?.as_str()?)?});
            let bots = body
                .get("bots")?
                .as_array()
                .filter(|bots| bots.len() <= 500)?;
            let bots = bots.iter().map(linked_bot).collect::<Option<Vec<_>>>()?;
            Some(Frame::Hello { place, bots })
        }
        "handoff" => {
            let body = Some(body).filter(|body| {
                only(
                    body,
                    &[
                        "t", "id", "to", "from", "thread", "text", "mode", "origin", "person",
                        "doneWhen", "files",
                    ],
                )
            })?;
            let from =
                obj(body.get("from")?).filter(|from| only(from, &["botId", "name", "threadId"]))?;
            let from_bot = id(from, "botId")?;
            let from_thread = id(from, "threadId")?;
            let from_name = name(from.get("name")?.as_str()?)?;
            let origin =
                obj(body.get("origin")?).filter(|origin| only(origin, &["kind", "quote"]))?;
            let origin_kind = one_of(origin, "kind", &["person", "routine", "outside"])?;
            let quote = optional(origin, "quote", 2_000)?;
            Some(Frame::Handoff(Box::new(Handoff {
                to: id(body, "to")?,
                thread: id(body, "thread")?,
                text: text(body, "text", 12_000)?,
                mode: one_of(body, "mode", &["work", "consult", "notify"])?,
                person: optional(body, "person", 120)?,
                done_when: optional(body, "doneWhen", 2_000)?,
                files: files(body)?,
                id: id(body, "id")?,
                from_bot,
                from_name,
                from_thread,
                origin: origin_kind,
                quote,
            })))
        }
        "result" => {
            let body = Some(body)
                .filter(|body| only(body, &["t", "id", "ok", "text", "outcome", "files"]))?;
            body.get("ok")?.as_bool()?;
            text(body, "text", 200_000)?;
            optional(body, "outcome", 40)?;
            files(body)?;
            Some(Frame::Result {
                id: id(body, "id")?,
            })
        }
        "done" => Some(Frame::Done {
            id: id(Some(body).filter(|b| only(b, &["t", "id"]))?, "id")?,
        }),
        "cancel" => Some(Frame::Cancel {
            id: id(Some(body).filter(|b| only(b, &["t", "id"]))?, "id")?,
        }),
        "bye" => only(body, &["t"]).then_some(Frame::Bye),
        _ => None,
    }
}

/// What taking a frame asks of the caller.
#[derive(Default)]
pub struct Taken {
    pub changed: bool,
    pub send: Vec<Value>,
    pub dropped: bool,
    /// Hand-offs refused now: the bytes that came ahead of them go.
    pub unspool: Vec<String>,
    /// Hand-offs not known yet that this place may run: the caller starts them.
    pub accept: Vec<Handoff>,
    /// Hand-offs the other place stopped while they have not ended: the caller stops them.
    pub cancel: Vec<String>,
}

/// What the assignment here that ran a hand-off ended with, by its id.
pub type Child<'a> = &'a dyn Fn(&str) -> Option<String>;

const MASKED: &str =
    "(Something here read as a secret, so it was masked before this crossed to the other place.)";
const FRAME_TEXT_MAX: usize = 200_000;

/// Words as they cross: a secret in them is masked first and the words say so (Node `crossing`).
#[cfg(any(unix, feature = "contract-fixture"))]
pub fn crossing(text: &str) -> String {
    let masked = crate::template_privacy::redact_credentials(text, &[]);
    if masked == text {
        return text.chars().take(FRAME_TEXT_MAX).collect();
    }
    let room = FRAME_TEXT_MAX - MASKED.chars().count() - 2;
    format!(
        "{}\n\n{MASKED}",
        masked.chars().take(room).collect::<String>()
    )
}

#[cfg(not(any(unix, feature = "contract-fixture")))]
pub fn crossing(text: &str) -> String {
    text.chars().take(FRAME_TEXT_MAX).collect()
}

pub fn result_frame(id: &str, work: &Value, child: Child<'_>) -> Option<Value> {
    let done = work.get("done")?;
    let kept = done.get("text").and_then(Value::as_str).map(str::to_owned);
    let words = kept
        .or_else(|| child(work.get("child")?.as_str()?))
        .unwrap_or_else(|| {
            if done["ok"] == true {
                GONE.to_owned()
            } else {
                String::new()
            }
        });
    let mut frame = json!({"t": "result", "id": id, "ok": done["ok"], "text": crossing(&words)});
    if let Some(outcome) = done.get("outcome") {
        frame["outcome"] = outcome.clone();
    }
    Some(frame)
}

/// A hand-off this place will not run: its refusal is kept as the result, and goes to the place that asked.
pub fn refuse(
    state: &mut Map<String, Value>,
    key: &str,
    id: &str,
    from: &str,
    person: Option<String>,
    now: u64,
    words: &str,
) -> Value {
    let mut work = json!({"peer": key, "root": format!("link-{id}"), "from": from, "at": now});
    if let Some(person) = person {
        work["person"] = Value::from(person);
    }
    work["done"] = json!({"ok": false, "outcome": "refused", "text": words});
    let frame = result_frame(id, &work, &|_| None).unwrap_or(Value::Null);
    if let Some(rows) = state.get_mut("work").and_then(Value::as_object_mut) {
        rows.insert(id.to_owned(), work);
    }
    frame
}

/// `runs`: this place runs work for another place, so a hand-off not known yet is for the caller to start.
pub fn take(
    state: &mut Map<String, Value>,
    key: &str,
    frame: Frame,
    now: u64,
    runs: Option<Child<'_>>,
) -> Taken {
    let child: Child<'_> = runs.unwrap_or(&|_| None);
    let mut taken = Taken::default();
    let field = if state["peers"].get(key).is_some() {
        "peers"
    } else {
        "links"
    };
    let Some(peer) = state.get(field).and_then(|peers| peers.get(key)).cloned() else {
        return taken;
    };
    match frame {
        Frame::Hello { place, bots } => {
            if place["id"] != peer["place"]["id"] {
                return taken;
            }
            let bots = Value::Array(bots);
            if place != peer["place"] || bots != peer["bots"] {
                if let Some(known) = state[field].get_mut(key) {
                    known["place"] = place;
                    known["bots"] = bots;
                }
                taken.changed = true;
            }
        }
        Frame::Handoff(handoff) => {
            let id = handoff.id.clone();
            if ["from-", "here-", "room-"]
                .iter()
                .any(|start| id.starts_with(start))
            {
                return taken;
            }
            match state["work"].get(&id) {
                Some(work) => {
                    if work["peer"] == key
                        && let Some(frame) = result_frame(&id, work, child)
                    {
                        taken.send.push(frame);
                    }
                }
                None if runs.is_some() => taken.accept.push(*handoff),
                None => {
                    let Handoff {
                        from_name, person, ..
                    } = *handoff;
                    taken
                        .send
                        .push(refuse(state, key, &id, &from_name, person, now, REFUSED));
                    taken.unspool.push(id);
                    taken.changed = true;
                }
            }
        }
        Frame::Result { id } => taken.send.push(json!({"t": "done", "id": id})),
        Frame::Done { id } => {
            if let Some(work) = state["work"].get_mut(&id)
                && work["peer"] == key
                && work.get("done").is_some()
                && work.get("ackedAt").is_none()
            {
                work["ackedAt"] = Value::from(now);
                taken.changed = true;
            }
        }
        Frame::Cancel { id } => match state["work"].get(&id) {
            None => {
                let work = json!({
                    "peer": key, "root": format!("link-{id}"), "from": "", "at": now,
                    "done": {"ok": false, "outcome": "stopped", "text": STOPPED}
                });
                taken.send.extend(result_frame(&id, &work, child));
                state["work"][&id] = work;
                taken.changed = true;
            }
            Some(work) if work["peer"] == key => {
                if work.get("done").is_some() {
                    taken.send.extend(result_frame(&id, work, child));
                } else {
                    taken.cancel.push(id);
                }
            }
            Some(_) => {}
        },
        Frame::Bye => taken.dropped = true,
    }
    taken
}

/// A session with a place began: the results it has not acknowledged go again.
pub fn unacknowledged(state: &Map<String, Value>, key: &str, child: Child<'_>) -> Vec<Value> {
    let Some(rows) = state["work"].as_object() else {
        return Vec::new();
    };
    rows.iter()
        .filter(|(_, work)| work["peer"] == key && work.get("ackedAt").is_none())
        .filter_map(|(id, work)| result_frame(id, work, child))
        .collect()
}

/// Old results and threads go (Node `prune`). True when something did.
pub fn prune(state: &mut Map<String, Value>, now: u64) -> bool {
    let mut dropped = false;
    if let Some(rows) = state.get_mut("work").and_then(Value::as_object_mut) {
        let before = rows.len();
        rows.retain(|_, work| {
            if work.get("done").is_none() {
                return true;
            }
            let at = |field: &str| work.get(field).and_then(Value::as_f64).unwrap_or(0.0);
            match work.get("ackedAt") {
                Some(_) => now as f64 - at("ackedAt") <= KEEP_ACKED_MS as f64,
                None => now as f64 - at("at") <= KEEP_RESULTS_MS as f64,
            }
        });
        dropped |= rows.len() != before;
        dropped |= oldest(
            rows,
            |_, work| work["peer"].as_str().unwrap_or("").to_owned(),
            |work| work.get("done").is_some(),
        );
    }
    if let Some(rows) = state.get_mut("threads").and_then(Value::as_object_mut) {
        let before = rows.len();
        rows.retain(|_, thread| {
            now as f64 - thread["at"].as_f64().unwrap_or(0.0) <= KEEP_THREADS_MS as f64
        });
        dropped |= rows.len() != before;
        dropped |= oldest(
            rows,
            |key, _| key.split(':').next().unwrap_or("").to_owned(),
            |_| true,
        );
    }
    dropped
}

/// The records of one place beyond what is kept: the oldest of those that may go.
fn oldest(
    rows: &mut Map<String, Value>,
    peer_of: impl Fn(&str, &Value) -> String,
    may_go: impl Fn(&Value) -> bool,
) -> bool {
    let mut per_peer: std::collections::HashMap<String, Vec<(String, f64)>> = Default::default();
    for (id, row) in rows.iter() {
        per_peer
            .entry(peer_of(id, row))
            .or_default()
            .push((id.clone(), row["at"].as_f64().unwrap_or(0.0)));
    }
    let mut dropped = false;
    for mine in per_peer.into_values() {
        let extra = mine.len().saturating_sub(PEER_RECORDS_MAX);
        let mut goes: Vec<_> = mine
            .into_iter()
            .filter(|(id, _)| rows.get(id).is_some_and(&may_go))
            .collect();
        goes.sort_by(|a, b| a.1.total_cmp(&b.1));
        for (id, _) in goes.into_iter().take(extra) {
            rows.shift_remove(&id);
            dropped = true;
        }
    }
    dropped
}
