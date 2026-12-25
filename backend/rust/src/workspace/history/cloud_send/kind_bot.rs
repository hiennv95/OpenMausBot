//! `PUT /api/cloud-send/kind` for a `bot:` key. Pinned Node: server/cloud-send-kinds.ts (`applyBotFields`).

use super::{Reads, answer, io_failed, roster_in, say, unserved};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use omb_backend::cloud_send::bot_fields::{self, Arrival, Place, Plan, Source};
use omb_backend::engine::provider_fleet::{builtin_driver, provider_fleet};
use omb_backend::skills::library::Library;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io;

const NOT_ON_CLOUD: &str = "This bot is not on My Cloud yet.";
const BAD_FIELDS: &str = "send the bot's fields as this computer holds them";

enum Done {
    Saved,
    NoBot,
    Invalid,
    Refused,
}

pub(super) async fn put(reads: &Reads, id: String, sent: &Value) -> Response {
    let flag = |name: &str| sent[name] == true;
    let source = Source {
        copy: flag("copy"),
        first: flag("first"),
    };
    let record = sent["record"].clone();
    let source_default = flag("sourceDefault");
    let computer = sent["computer"].as_str().map(str::to_owned);
    let Some(permit) = reads.slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let writes = reads.app.workspace.writes.get().cloned();
    let slot = match &writes {
        Some(writes) => match writes.slot() {
            Some(slot) => Some(slot),
            None => {
                return say(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "workspace write in progress",
                );
            }
        },
        None => None,
    };
    let lease = match &writes {
        Some(writes) => writes.writable.lease.clone(),
        None => reads.lease.clone(),
    }
    .lock_owned()
    .await;
    let reads = reads.clone();
    let done = tokio::task::spawn_blocking(move || -> io::Result<Done> {
        let _held = (permit, slot);
        let (bots, _, dir) = roster_in(&reads, &lease)?;
        let Some(bot) = bots.iter().find(|bot| bot["id"] == id.as_str()) else {
            return Ok(Done::NoBot);
        };
        let config = crate::workspace::provider_settings::read_config(&lease.open_root()?);
        let fleet = config.ok().and_then(|config| provider_fleet(&config).ok());
        let engine = |instance: &str| {
            let fleet = fleet.as_ref()?;
            match fleet.instances.iter().find(|entry| entry.id == instance) {
                Some(entry) => builtin_driver(&entry.driver).then_some(true),
                None => Some(false),
            }
        };
        let library = Library::new(dir.clone()).index();
        let place = Place {
            library: &library,
            engine: &engine,
        };
        let patch = match bot_fields::plan(bot, &record, &source, &place) {
            Plan::Invalid => return Ok(Done::Invalid),
            Plan::Refused => return Ok(Done::Refused),
            Plan::Set(patch) => patch,
        };
        let Some(writes) = &writes else {
            return Ok(Done::Refused);
        };
        let thread = |id: &str| {
            bots.iter()
                .find(|bot| bot["id"] == id)
                .and_then(|bot| bot["threadId"].as_str())
                .unwrap_or_default()
        };
        let write = |id: &str, patch: &[(&'static str, Option<Value>)]| {
            crate::workspace::writable::cloud_merge::bot_fields(
                &reads.app.workspace,
                writes,
                &lease,
                id,
                thread(id),
                patch,
            )
        };
        // Read before anything is written: what the person has said decides which MausBot and Chief stay.
        let written: HashSet<String> = writes.writable.messages.write(&lease, |tx| {
            let mut threads = HashSet::new();
            for thread in bots.iter().filter_map(|bot| bot["threadId"].as_str()) {
                let said = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM messages WHERE thread_id = ?1 AND json_extract(json, '$.role') = 'user')",
                        [thread],
                        |row| row.get::<_, bool>(0),
                    )
                    .map_err(io::Error::other)?;
                if said {
                    threads.insert(thread.to_owned());
                }
            }
            Ok(threads)
        })?;
        write(&id, &patch)?;
        if bot["movedTo"]["back"] == true {
            return Ok(Done::Saved);
        }
        let now = roster_in(&reads, &lease)?.0;
        let seed = starter(&dir);
        let arrival = Arrival {
            copy: source.copy,
            source_default,
            computer: computer.as_deref(),
            starter: seed.as_deref(),
        };
        for (other, patch) in bot_fields::handover(now, &id, &record, &arrival, &|thread| {
            written.contains(thread)
        }) {
            write(&other, &patch)?;
        }
        Ok(Done::Saved)
    })
    .await;
    match done {
        Ok(Ok(Done::Saved)) => answer(StatusCode::OK, json!({"v": 1, "ok": true})),
        Ok(Ok(Done::NoBot)) => say(StatusCode::CONFLICT, NOT_ON_CLOUD),
        Ok(Ok(Done::Invalid)) => say(StatusCode::BAD_REQUEST, BAD_FIELDS),
        Ok(Ok(Done::Refused)) => unserved(),
        Ok(Err(cause)) => io_failed("bots", &cause),
        Err(_) => say(
            StatusCode::SERVICE_UNAVAILABLE,
            "Could not read this computer's bots.",
        ),
    }
}

/// The bot this computer made for itself, by the ledger Node keeps of it; none where the ledger is missing or unreadable.
fn starter(dir: &std::path::Path) -> Option<String> {
    let bytes = std::fs::read(dir.join("default-bot.json")).ok()?;
    let ledger: Value = omb_backend::json_input::from_slice(&bytes).ok()?;
    ledger["places"][""].as_str().map(str::to_owned)
}
