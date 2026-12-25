//! `GET /api/cloud-send`: the summary of this server for a move, a send or a comparison. Pinned Node:
//! server/routes/cloud-send.ts, server/cloud-send.ts, server/cloud-copy-made.ts.

use super::manifest::{Asked, gather};
use super::{Caller, Reads, answer, data_root, io_failed, query, roster, unserved, valid_id};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use omb_backend::cloud_send::moves;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs::File;
use std::io;

const MADE_FILE: &str = "cloud-copy-made.json";

/// What this place made a bot with for a copy: the parts Node recorded, `Ok(None)` for a bot no copy asked it to make.
fn made_of(root: &File, id: &str) -> io::Result<Option<Option<Value>>> {
    let Some(read) = moves::read_file(root, MADE_FILE)? else {
        return Ok(Some(None));
    };
    let Some(bytes) = read else {
        return Ok(None);
    };
    let kept = omb_backend::json_input::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|file| match file.get("bots") {
            Some(Value::Object(bots)) => bots.get(id).cloned(),
            _ => None,
        });
    Ok(Some(kept.and_then(|entry| match entry.get("parts") {
        Some(parts @ (Value::Object(_) | Value::Array(_))) => Some(parts.clone()),
        _ => None,
    })))
}

fn kept_bot(item: &str) -> Option<&str> {
    item.strip_prefix("bot:").filter(|id| valid_id(id, 128))
}

pub(super) async fn summary_get(
    reads: &Reads,
    uri: &Uri,
    caller: &Caller,
    scope: Option<&HashSet<String>>,
) -> Response {
    let Some(permit) = reads.asset_slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let found = async {
        let (bots, rooms, dir) = roster(reads).await?;
        Ok::<_, io::Error>((bots, rooms, dir, data_root(reads).await?))
    }
    .await;
    let (bots, rooms, dir, root) = match found {
        Ok(found) => found,
        Err(cause) => return io_failed("move", &cause),
    };
    let item = query(uri, "item");
    let keep = item.as_deref().and_then(kept_bot).map(str::to_owned);
    let asked = Asked {
        bot: query(uri, "bot").filter(|bot| valid_id(bot, 128)),
        scope: scope.cloned(),
        move_: query(uri, "move").as_deref() == Some("1"),
        keep: keep.clone(),
    };
    let (reads, home) = (reads.clone(), caller.home);
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let bots = crate::workspace::projection::loaded_bots(&dir, bots)?;
        let gathered = match gather(&reads, &bots, &rooms, &dir, root, home, &asked) {
            Ok(gathered) => gathered,
            Err(refusal) => return Ok(*refusal),
        };
        let mut summary = gathered.summary;
        let made = match &keep {
            Some(id) => match made_of(&gathered.root, id)? {
                Some(made) => made,
                None => return Ok(unserved()),
            },
            None => None,
        };
        let listed = summary["items"].as_array().cloned().unwrap_or_default();
        let items: Vec<Value> = listed
            .into_iter()
            .filter(|entry| {
                item.as_deref().is_none_or(|item| {
                    entry["key"] == item
                        || (entry["kind"] == "skill"
                            && entry["bot"]
                                .as_str()
                                .is_some_and(|bot| item == format!("bot:{bot}")))
                })
            })
            .map(|mut entry| {
                if let Some(made) = &made
                    && Some(entry["key"].as_str().unwrap_or_default()) == item.as_deref()
                {
                    entry["made"] = made.clone();
                }
                entry
            })
            .collect();
        summary["items"] = Value::Array(items);
        summary["vault"] = json!(1);
        summary["chats"] = json!(1);
        Ok::<_, io::Error>(answer(StatusCode::OK, summary))
    })
    .await;
    match result {
        Ok(Ok(response)) => response,
        Ok(Err(cause)) => io_failed("move", &cause),
        Err(_) => io_failed("move", &io::Error::other("the read did not finish")),
    }
}
