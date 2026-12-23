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

pub enum Frame {
    Hello {
        place: Value,
        bots: Vec<Value>,
    },
    Handoff {
        id: String,
        from: String,
        person: Option<String>,
    },
    Result {
        id: String,
    },
    Done {
        id: String,
    },
    Cancel {
        id: String,
    },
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

fn files(body: &Map<String, Value>) -> Option<()> {
    let Some(files) = body.get("files") else {
        return Some(());
    };
    let files = files.as_array().filter(|files| files.len() <= 20)?;
    for file in files {
        let file = obj(file).filter(|file| only(file, &["name", "mime", "kind", "bytes"]))?;
        let label = text(file, "name", 255).filter(|label| !label.is_empty())?;
        text(file, "mime", 200)?;
        one_of(file, "kind", &["image", "file"])?;
        let bytes = file.get("bytes")?.as_f64()?;
        (bytes >= 0.0 && bytes.fract() == 0.0).then_some(label)?;
    }
    Some(())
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
            id(from, "botId")?;
            id(from, "threadId")?;
            let from_name = name(from.get("name")?.as_str()?)?;
            let origin =
                obj(body.get("origin")?).filter(|origin| only(origin, &["kind", "quote"]))?;
            one_of(origin, "kind", &["person", "routine", "outside"])?;
            optional(origin, "quote", 2_000)?;
            id(body, "to")?;
            id(body, "thread")?;
            text(body, "text", 12_000)?;
            one_of(body, "mode", &["work", "consult", "notify"])?;
            let person = optional(body, "person", 120)?;
            optional(body, "doneWhen", 2_000)?;
            files(body)?;
            Some(Frame::Handoff {
                id: id(body, "id")?,
                from: from_name,
                person,
            })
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
}

fn result_frame(id: &str, work: &Value) -> Option<Value> {
    let done = work.get("done")?;
    let words = done
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or(if done["ok"] == true { GONE } else { "" });
    let mut frame = json!({"t": "result", "id": id, "ok": done["ok"], "text": words.chars().take(200_000).collect::<String>()});
    if let Some(outcome) = done.get("outcome") {
        frame["outcome"] = outcome.clone();
    }
    Some(frame)
}

fn refuse(
    state: &mut Map<String, Value>,
    key: &str,
    id: &str,
    from: &str,
    person: Option<String>,
    now: u64,
) -> Value {
    let mut work = json!({"peer": key, "root": format!("link-{id}"), "from": from, "at": now});
    if let Some(person) = person {
        work["person"] = Value::from(person);
    }
    work["done"] = json!({"ok": false, "outcome": "refused", "text": REFUSED});
    let frame = result_frame(id, &work).unwrap_or(Value::Null);
    if let Some(rows) = state.get_mut("work").and_then(Value::as_object_mut) {
        rows.insert(id.to_owned(), work);
    }
    frame
}

pub fn take(state: &mut Map<String, Value>, key: &str, frame: Frame, now: u64) -> Taken {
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
        Frame::Handoff { id, from, person } => {
            if ["from-", "here-", "room-"]
                .iter()
                .any(|start| id.starts_with(start))
            {
                return taken;
            }
            match state["work"].get(&id) {
                Some(work) => {
                    if work["peer"] == key
                        && let Some(frame) = result_frame(&id, work)
                    {
                        taken.send.push(frame);
                    }
                }
                None => {
                    taken.send.push(refuse(state, key, &id, &from, person, now));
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
                taken.send.extend(result_frame(&id, &work));
                state["work"][&id] = work;
                taken.changed = true;
            }
            Some(work) if work["peer"] == key => taken.send.extend(result_frame(&id, work)),
            Some(_) => {}
        },
        Frame::Bye => taken.dropped = true,
    }
    taken
}

/// A session with a place began: the results it has not acknowledged go again.
pub fn unacknowledged(state: &Map<String, Value>, key: &str) -> Vec<Value> {
    let Some(rows) = state["work"].as_object() else {
        return Vec::new();
    };
    rows.iter()
        .filter(|(_, work)| work["peer"] == key && work.get("ackedAt").is_none())
        .filter_map(|(id, work)| result_frame(id, work))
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
