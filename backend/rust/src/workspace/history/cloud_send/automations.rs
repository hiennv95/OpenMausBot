//! The routines and webhooks a move reads, carries and switches. Pinned Node: server/cloud-send-kinds.ts,
//! server/bot-moves.ts. Where either store holds a form this server does not keep, a read says so and the route refuses.

use super::{Reads, answer, io_failed, roster_in, say, unserved};
use crate::workspace::routines::{self, bot_present};
use crate::workspace::webhooks::{self, FileKeys, present};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use omb_backend::cloud_send::automations::{self, Listed};
use omb_backend::cloud_send::moves::read_file;
use omb_backend::routines::schedule::Refused;
use omb_backend::routines::store::{EVENTS_FILE as ROUTINE_EVENTS, ROUTINES_FILE, Routines};
use omb_backend::webhooks::{EVENTS_FILE as WEBHOOK_EVENTS, WEBHOOKS_FILE, Webhooks};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::fs::File;
use std::io;

const BAD_ROUTINE: &str = "send the routine as this computer holds it";
const BOT_MISSING: &str = "This routine's bot is not on My Cloud yet.";

/// The routines and webhooks as the stores load them.
pub(in crate::workspace) struct Held {
    pub routines: Routines,
    pub webhooks: Webhooks,
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

/// A store file's text: `Some(None)` where it is not there, `None` where it cannot be read as text.
fn text_of(root: &File, name: &str) -> io::Result<Option<Option<String>>> {
    Ok(match read_file(root, name)? {
        None => Some(None),
        Some(None) => None,
        Some(Some(bytes)) => String::from_utf8(bytes).ok().map(Some),
    })
}

/// Both stores, or `None` where one holds what this server does not keep (event routes, runs, a row it reads differently).
pub(in crate::workspace) fn read(root: &File) -> io::Result<Option<Held>> {
    for events in [ROUTINE_EVENTS, WEBHOOK_EVENTS] {
        if !matches!(text_of(root, events)?, Some(None)) {
            return Ok(None);
        }
    }
    let (Some(routines), Some(webhooks)) =
        (text_of(root, ROUTINES_FILE)?, text_of(root, WEBHOOKS_FILE)?)
    else {
        return Ok(None);
    };
    let now = now_ms();
    let Ok(routines) = omb_backend::routines::store::load(routines.as_deref(), now) else {
        return Ok(None);
    };
    let Ok(webhooks) = Webhooks::load(webhooks.as_deref(), false, now) else {
        return Ok(None);
    };
    Ok(webhooks.file_text().map(|_| Held { routines, webhooks }))
}

fn rows(held: &Held) -> (Vec<Value>, Vec<Value>) {
    (
        held.routines
            .routines
            .iter()
            .map(omb_backend::routines::object::JsObject::to_value)
            .collect(),
        held.webhooks.list(),
    )
}

/// What a summary lists of them, routines first.
pub(in crate::workspace) fn listed(held: &Held, data_dir: &str) -> Option<Vec<Listed>> {
    let (routines, webhooks) = rows(held);
    let routines = routines
        .iter()
        .map(|routine| automations::routine_item(routine, data_dir, &held.routines.runs));
    let webhooks = webhooks
        .iter()
        .map(|hook| automations::webhook_item(hook, data_dir));
    routines.chain(webhooks).collect::<Result<_, _>>().ok()
}

/// The finished runs of the routines here, by id with their routine's; `bot`: that bot's routines' only.
pub(super) fn run_ids(held: &Held, bot: Option<&str>) -> Vec<Value> {
    let (routines, _) = rows(held);
    let mut ids: Vec<(String, Value)> = held
        .routines
        .runs
        .iter()
        .filter(|run| {
            automations::carried(run)
                && bot.is_none_or(|bot| {
                    routines.iter().any(|routine| {
                        routine["id"] == run["routineId"]
                            && routine["botId"] == bot
                            && routine["target"] == "bot"
                    })
                })
        })
        .filter_map(|run| Some((run["id"].as_str()?.to_owned(), run["routineId"].clone())))
        .collect();
    ids.sort_by(|a, b| a.0.cmp(&b.0));
    ids.into_iter()
        .map(|(id, routine)| json!({"id": id, "routine": routine}))
        .collect()
}

pub(in crate::workspace) fn switches(held: &Held, bot: Option<&str>) -> Vec<Value> {
    let (routines, webhooks) = rows(held);
    automations::switches(&routines, &webhooks, bot)
}

/// The routines and webhooks of this bot, by key and whether each is on.
pub(in crate::workspace) fn of_bot(held: &Held, bot: &str) -> Vec<(String, bool)> {
    let (routines, webhooks) = rows(held);
    let named = |kind: &str, rows: &[Value]| -> Vec<(String, bool)> {
        rows.iter()
            .filter(|row| row["botId"] == bot)
            .map(|row| {
                (
                    format!("{kind}:{}", row["id"].as_str().unwrap_or_default()),
                    row["enabled"] == true,
                )
            })
            .collect()
    };
    let mut keys = named("routine", &routines);
    keys.extend(named("webhook", &webhooks));
    keys
}

pub(in crate::workspace) enum Switched {
    Done,
    /// Node refuses to switch on a routine that runs once and whose time has passed, in these words.
    Passed(String),
    Cannot,
}

const CANNOT: io::Result<Switched> = Ok(Switched::Cannot);

/// `routines.update(id, { enabled })` or `webhooks.update(id, { enabled })`, saved; one that is gone is done.
pub(in crate::workspace) fn switch(
    lease: &WorkspaceLease,
    key: &str,
    on: bool,
) -> io::Result<Switched> {
    lease.ensure_current()?;
    let root = lease.open_root()?;
    let Some(mut held) = read(&root)? else {
        return CANNOT;
    };
    let now = now_ms();
    let patch = json!({ "enabled": on });
    match key.split_once(':') {
        Some(("routine", id)) => {
            let before = held.routines.fingerprint();
            let present = bot_present(lease)?;
            let zone = jiff::tz::TimeZone::system();
            match held.routines.update(id, &patch, now, &zone, &present) {
                Ok(None) => return Ok(Switched::Done),
                Ok(Some(_)) => {}
                Err(Refused::Status(400, message))
                    if message.starts_with("Its time has passed") =>
                {
                    return Ok(Switched::Passed(message));
                }
                Err(_) => return CANNOT,
            }
            if !on {
                held.routines.cancel_queued(id, true, now);
            }
            routines::save(lease, &held.routines, &before, now)?;
        }
        Some(("webhook", id)) => {
            let present = present(lease)?;
            match held.webhooks.update(id, &patch, now, &present) {
                Ok(None) => return Ok(Switched::Done),
                Ok(Some(_)) => {}
                Err(_) => return CANNOT,
            }
            webhooks::save(&root, &held.webhooks)?;
        }
        _ => return CANNOT,
    }
    automations::stamp();
    Ok(Switched::Done)
}

/// `routines.removeForBot`: the routines of a bot that went into a team are gone from here.
pub(in crate::workspace) fn remove_for_bot(
    lease: &WorkspaceLease,
    bot: &str,
) -> io::Result<Switched> {
    lease.ensure_current()?;
    let Some(mut held) = read(&lease.open_root()?)? else {
        return CANNOT;
    };
    let before = held.routines.fingerprint();
    let ids: Vec<String> = held
        .routines
        .routines
        .iter()
        .filter(|routine| routine.get("botId") == Some(&Value::from(bot)))
        .filter_map(|routine| routine.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    if ids.is_empty() {
        return Ok(Switched::Done);
    }
    let now = now_ms();
    for id in &ids {
        held.routines.cancel_queued(id, false, now);
        held.routines.remove(id);
    }
    routines::save(lease, &held.routines, &before, now)?;
    automations::stamp();
    Ok(Switched::Done)
}

enum Done {
    Saved,
    Held,
    Plain(StatusCode, String),
    Unserved,
}

fn refused(refusal: Refused) -> Done {
    match refusal {
        Refused::Status(status, message) => Done::Plain(
            StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            message.chars().take(300).collect(),
        ),
        Refused::Unsupported(_) => Done::Unserved,
    }
}

fn plain(status: StatusCode, message: &str) -> Done {
    Done::Plain(status, message.to_owned())
}

/// `None` where a store holds what this server does not keep.
pub(super) async fn get(reads: &Reads, webhook: bool, id: &str) -> Option<Response> {
    let id = id.to_owned();
    let lease = reads.lease.clone().lock_owned().await;
    let found = tokio::task::spawn_blocking(move || -> io::Result<Option<Option<Value>>> {
        lease.ensure_current()?;
        let dir = lease.directory().to_string_lossy().into_owned();
        let Some(held) = read(&lease.open_root()?)? else {
            return Ok(None);
        };
        let (routines, webhooks) = rows(&held);
        let found = if webhook { webhooks } else { routines };
        let Some(record) = found.into_iter().find(|row| row["id"] == id.as_str()) else {
            return Ok(Some(None));
        };
        let mut body = if webhook {
            json!({"record": record})
        } else {
            automations::routine_record(&record, &held.routines.runs)
        };
        body["v"] = json!(1);
        body["dataDir"] = json!(dir);
        Ok(Some(Some(body)))
    })
    .await;
    Some(match found {
        Ok(Ok(Some(Some(body)))) => answer(StatusCode::OK, body),
        Ok(Ok(Some(None))) => say(StatusCode::NOT_FOUND, "not here"),
        Ok(Ok(None)) => return None,
        Ok(Err(cause)) => io_failed("automations", &cause),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    })
}

pub(super) async fn put(reads: &Reads, webhook: bool, id: String, sent: &Value) -> Response {
    let sent = sent.clone();
    let Some(permit) = reads.slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let lease = reads.lease.clone().lock_owned().await;
    let reads = reads.clone();
    let done = tokio::task::spawn_blocking(move || -> io::Result<Done> {
        let _permit = permit;
        let (bots, _, dir) = roster_in(&reads, &lease)?;
        let root = lease.open_root()?;
        let Some(held) = read(&root)? else {
            return Ok(Done::Unserved);
        };
        let held_already = if webhook {
            held.webhooks.exists(&id)
        } else {
            held.routines.find(&id).is_some()
        };
        if sent["absent"] == true && held_already {
            return Ok(Done::Held);
        }
        let record = &sent["record"];
        if !record.is_object() {
            return Ok(plain(StatusCode::BAD_REQUEST, "send the item's record"));
        }
        let from = sent["dataDir"].as_str().unwrap_or_default();
        let to = dir.to_string_lossy();
        let now = now_ms();
        if webhook {
            if record.get("id").is_some_and(|named| named != id.as_str()) {
                return Ok(plain(
                    StatusCode::BAD_REQUEST,
                    "the record names another item",
                ));
            }
            let mut record = record.clone();
            if automations::rebased(&mut record, from, &to).is_err() {
                return Ok(Done::Unserved);
            }
            record["id"] = json!(id);
            if !automations::webhook_readable(&record) {
                return Ok(Done::Unserved);
            }
            let present = present(&lease)?;
            let mut keys = FileKeys {
                root: &root,
                failed: false,
            };
            let mut next = held.webhooks;
            if let Err(refusal) = next.adopt(&record, now, &present, &mut keys) {
                return Ok(refused(refusal));
            }
            if keys.failed {
                return Err(io::Error::other("webhook key"));
            }
            webhooks::save(&root, &next)?;
        } else {
            if !automations::routine_schema(record) {
                return Ok(plain(StatusCode::BAD_REQUEST, BAD_ROUTINE));
            }
            let Ok(Some(row)) = automations::routine_arrival(record, from, &to) else {
                return Ok(Done::Unserved);
            };
            let ids = |key: &str| row.get(key).and_then(Value::as_str).map(str::to_owned);
            let routine_bots = ids("botId").into_iter().chain(
                row.get("botIds")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|bot| bot.as_str().map(str::to_owned)),
            );
            if !routine_bots
                .into_iter()
                .all(|bot| bots.iter().any(|known| known["id"] == bot.as_str()))
            {
                return Ok(plain(StatusCode::CONFLICT, BOT_MISSING));
            }
            let routine = ids("id").unwrap_or_default();
            let Ok(arriving) = automations::arriving_runs(sent.get("runs"), &routine, from, &to)
            else {
                return Ok(Done::Unserved);
            };
            let before = held.routines.fingerprint();
            let mut next = held.routines;
            if let Err(refusal) = next.adopt(&row, now) {
                return Ok(refused(refusal));
            }
            let held_ids: std::collections::HashSet<String> = next
                .runs
                .iter()
                .filter_map(|run| run["id"].as_str().map(str::to_owned))
                .collect();
            next.runs.extend(
                arriving
                    .into_iter()
                    .filter(|run| run["id"].as_str().is_some_and(|id| !held_ids.contains(id))),
            );
            // Past this Node's store drops runs of its own choosing as it saves.
            if next.runs.len() > automations::MAX_RUNS {
                return Ok(Done::Unserved);
            }
            routines::save(&lease, &next, &before, now)?;
        }
        automations::stamp();
        Ok(Done::Saved)
    })
    .await;
    match done {
        Ok(Ok(Done::Saved)) => answer(StatusCode::OK, json!({"v": 1, "ok": true})),
        Ok(Ok(Done::Held)) => answer(
            StatusCode::CONFLICT,
            json!({"error": "My Cloud has its own of this already.", "held": true}),
        ),
        Ok(Ok(Done::Plain(status, message))) => say(status, &message),
        Ok(Ok(Done::Unserved)) => unserved(),
        Ok(Err(cause)) => io_failed("automations", &cause),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}
