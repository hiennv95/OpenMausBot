use super::{ConversationWrites, Gate, error, publish_task_change, settings};
use crate::{
    desktop::FixturePeer,
    workspace::{DEFAULT_PAGE, history, projection::StoredBots},
};
use axum::extract::{FromRequest, Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, body::Bytes};
use omb_backend::workspace_lease::WorkspaceLease;
use omb_backend::{
    companion::scrub,
    registry::{
        BotThreadMetadata, MessagePin, ThreadArchive, ThreadLinkChange, ThreadSnooze,
        ThreadTimestamp,
    },
    thread_link::ThreadLink,
};
use serde_json::{Map, Value, json};

pub(super) async fn patch(
    State(writes): State<ConversationWrites>,
    Path((bot, thread)): Path<(String, String)>,
    request: Request,
) -> Response {
    #[cfg(feature = "contract-fixture")]
    let companion = request
        .extensions()
        .get::<omb_backend::companion::direct::origin::CompanionThreadMetadata>()
        .is_some();
    #[cfg(not(feature = "contract-fixture"))]
    let companion = false;
    let peer = match writes.peer(request.headers(), companion) {
        Ok(peer) => peer,
        Err(refusal) => return crate::protocol::refusal_response(refusal),
    };
    let bytes = match Bytes::from_request(request, &()).await {
        Ok(bytes) => bytes,
        Err(refusal) => return refusal.into_response(),
    };
    let Ok(Value::Object(body)) = serde_json::from_slice(&bytes) else {
        return error(StatusCode::BAD_REQUEST, "body must be a JSON object");
    };
    let Some(slot) = writes.slot() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        writes
            .with_lease(Gate::Write, |lease| {
                persist(&writes, lease, &bot, &thread, &body, peer)
            })
            .unwrap_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())
    })
    .await
    .unwrap_or_else(|_| failed())
}

fn persist(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    id: &str,
    thread: &str,
    body: &Map<String, Value>,
    peer: FixturePeer,
) -> Response {
    let workspace = &writes.app.workspace;
    let mut state = workspace.state.lock().expect("workspace lock");
    let Some(bot) = state.snapshot["bots"]
        .as_array_mut()
        .expect("projected bots")
        .iter_mut()
        .find(|bot| bot["id"] == id)
    else {
        return error(StatusCode::NOT_FOUND, "no such task");
    };
    if !bot["tasks"]
        .as_array()
        .expect("projected tasks")
        .iter()
        .any(|task| task["threadId"] == thread)
    {
        return error(StatusCode::NOT_FOUND, "no such task");
    }
    if body.keys().any(|key| {
        !matches!(
            key.as_str(),
            "title" | "pinned" | "archivedAt" | "pinnedMessageId" | "snoozedUntil" | "link"
        )
    }) {
        return error(StatusCode::BAD_REQUEST, "unsupported thread setting");
    }
    let title = body.get("title").and_then(Value::as_str);
    let title_changed = title.is_some();
    if body.contains_key("title") && title.is_none() {
        return error(StatusCode::BAD_REQUEST, "title must be a string");
    }
    let archive = match body.get("archivedAt") {
        None => None,
        Some(Value::Null) => Some(ThreadArchive::Restore),
        Some(Value::Number(number)) => {
            ThreadTimestamp::new(number.clone()).map(ThreadArchive::Archived)
        }
        _ => None,
    };
    if body.contains_key("archivedAt") && archive.is_none() {
        return error(
            StatusCode::BAD_REQUEST,
            "archivedAt must be a timestamp, or null to unarchive",
        );
    }
    let pinned = body.get("pinned").and_then(Value::as_bool);
    if body.contains_key("pinned") && pinned.is_none() {
        return error(StatusCode::BAD_REQUEST, "pinned must be a boolean");
    }
    let Ok(mut edit) = BotThreadMetadata::new(title, pinned) else {
        return error(
            StatusCode::BAD_REQUEST,
            "title ends in a split UTF-16 character",
        );
    };

    let history = &writes.history;
    if let Some(raw) = body.get("snoozedUntil") {
        let snooze = match raw {
            Value::Null => Some(ThreadSnooze::Clear),
            Value::Number(number) => ThreadTimestamp::new(number.clone()).map(ThreadSnooze::Set),
            _ => None,
        };
        let Some(snooze) = snooze else {
            return error(
                StatusCode::BAD_REQUEST,
                "snoozedUntil must be a timestamp, 0 to snooze until activity, or null to wake now",
            );
        };
        edit = edit.with_snooze(snooze);
    }
    if let Some(raw) = body.get("link") {
        let link = match raw {
            Value::Null => Some(ThreadLinkChange::Clear),
            Value::String(url) => ThreadLink::parse(url).map(ThreadLinkChange::Set),
            _ => None,
        };
        let Some(link) = link else {
            return error(
                StatusCode::BAD_REQUEST,
                "link must be an http(s) address of at most 2048 characters, or null to remove it",
            );
        };
        edit = edit.with_link(link);
    }
    let message_pin = body.get("pinnedMessageId");
    if let Some(pin) = message_pin {
        let valid = match pin {
            Value::Null => Some(MessagePin::Clear),
            Value::String(id) if id.is_empty() => Some(MessagePin::Clear),
            Value::String(id) => match history.contains_message(thread, id) {
                Ok(true) => Some(MessagePin::Set(id.clone())),
                Ok(false) => None,
                Err(_) => return failed(),
            },
            _ => None,
        };
        let Some(pin) = valid else {
            return error(
                StatusCode::BAD_REQUEST,
                "pinnedMessageId must belong to this thread",
            );
        };
        edit = edit.with_message_pin(pin);
    }
    if let Some(archive) = archive {
        edit = edit.with_archive(archive);
    }
    let active = bot["threadId"].as_str().expect("selected thread");
    let Ok(Some(page)) = history.page(active, DEFAULT_PAGE, history::Anchor::Latest) else {
        return failed();
    };
    let saved = match writes.writable.stored() {
        Some(mut stored) => save_stored(&mut stored, lease, bot, id, thread, &edit),
        #[cfg(feature = "contract-fixture")]
        None => save_listed(
            lease,
            bot,
            (id, thread),
            &edit,
            (body.contains_key("archivedAt"), message_pin.is_some()),
        ),
        #[cfg(not(feature = "contract-fixture"))]
        None => Err(std::io::Error::other("no stored bots")),
    };
    let result = match saved {
        Ok(result) => result,
        Err(cause) => {
            eprintln!("conversation edit failed: {cause}");
            return failed();
        }
    };
    if title_changed {
        writes.followers.retitle(id, thread, &result["title"]);
    }
    let mut response = settings(bot);
    response["messages"] = Value::Array(page.messages);
    response["activeLeafId"] = json!(page.active_leaf_id);
    response["hasMore"] = json!(page.has_more);
    let whole = settings(bot);
    publish_task_change(workspace, &mut state, &whole, thread);
    let mut output = json!({ "bot": response, "task": result });
    if matches!(peer, FixturePeer::Companion) {
        scrub(&mut output);
    }
    Json(output).into_response()
}

fn save_stored(
    stored: &mut StoredBots,
    lease: &WorkspaceLease,
    bot: &mut Value,
    id: &str,
    thread: &str,
    edit: &BotThreadMetadata,
) -> std::io::Result<Value> {
    let next = stored
        .reproject(id, thread, |task| {
            edit.apply(task);
            true
        })?
        .expect("an applied edit");
    edit.save(lease, id, thread, next.kept())?;
    let result = next.task(thread);
    stored.commit(next, true, bot);
    Ok(result)
}

#[cfg(feature = "contract-fixture")]
fn save_listed(
    lease: &WorkspaceLease,
    bot: &mut Value,
    (id, thread): (&str, &str),
    edit: &BotThreadMetadata,
    (archives, pins_message): (bool, bool),
) -> std::io::Result<Value> {
    use crate::workspace::projection::{MainProjection, counts_as_unread, mirror_active_task};
    use crate::workspace::snapshot_cache::expire_snooze;
    let active = bot["threadId"].as_str().expect("selected thread");
    let mirror_pin = active == thread && pins_message;
    let plan = archives
        .then(|| {
            MainProjection::read(lease, id, active, |_, tasks| {
                let target = tasks.iter_mut().find(|task| task["threadId"] == thread)?;
                edit.apply(target.as_object_mut()?);
                Some(())
            })
            .ok_or_else(|| std::io::Error::other("cannot re-project the main thread"))
        })
        .transpose()?;
    let stored_title = edit.save(
        lease,
        id,
        thread,
        plan.as_ref().and_then(|plan| plan.kept.as_deref()),
    )?;
    let task = bot["tasks"]
        .as_array_mut()
        .expect("projected tasks")
        .iter_mut()
        .find(|task| task["threadId"] == thread)
        .expect("edited task");
    edit.apply(task.as_object_mut().expect("projected task"));
    let mut result = task.clone();
    expire_snooze(&mut result);
    if let Some(title) = stored_title {
        result["title"] = title;
    }
    if let Some(plan) = plan {
        plan.apply(bot);
        bot["unread"] = json!(
            bot["tasks"]
                .as_array()
                .expect("projected tasks")
                .iter()
                .any(counts_as_unread)
        );
    }
    if mirror_pin {
        mirror_active_task(bot);
    }
    Ok(result)
}

fn failed() -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "couldn't change that conversation",
    )
}
