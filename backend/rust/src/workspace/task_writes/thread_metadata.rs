use super::{TaskWrites, error, history, selection::settings};
use crate::{
    desktop::FixturePeer,
    workspace::{
        DEFAULT_PAGE,
        projection::{MainProjection, counts_as_unread, mirror_active_task},
        snapshot_cache::expire_snooze,
    },
};
use axum::extract::{FromRequest, Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, body::Bytes};
use omb_backend::workspace_lease::WorkspaceLease;
use omb_backend::{
    companion::direct::origin::{CompanionThreadMetadata, scrub},
    registry::{
        BotThreadMetadata, MessagePin, ThreadArchive, ThreadLinkChange, ThreadSnooze,
        ThreadTimestamp,
    },
    thread_link::ThreadLink,
};
use serde_json::{Map, Value, json};

pub(super) async fn patch(
    State(writes): State<TaskWrites>,
    Path((bot, thread)): Path<(String, String)>,
    request: Request,
) -> Response {
    let peer = if request
        .extensions()
        .get::<CompanionThreadMetadata>()
        .is_some()
    {
        FixturePeer::Companion
    } else {
        match writes
            .app
            .desktop
            .authorize_fixture_mutation(request.headers())
        {
            Ok(peer) => peer,
            Err(refusal) => return crate::protocol::refusal_response(refusal),
        }
    };
    let bytes = match Bytes::from_request(request, &()).await {
        Ok(bytes) => bytes,
        Err(refusal) => return refusal.into_response(),
    };
    let Ok(Value::Object(body)) = serde_json::from_slice(&bytes) else {
        return error(StatusCode::BAD_REQUEST, "body must be a JSON object");
    };
    let Ok(permit) = writes.pending.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        writes
            .live
            .with_write_lease(&writes.lease, |lease| {
                persist(&writes, lease, &bot, &thread, &body, peer)
            })
            .unwrap_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())
    })
    .await
    .unwrap_or_else(|_| failed())
}

fn persist(
    writes: &TaskWrites,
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
    let Some(index) = bot["tasks"]
        .as_array()
        .expect("projected tasks")
        .iter()
        .position(|task| task["threadId"] == thread)
    else {
        return error(StatusCode::NOT_FOUND, "no such task");
    };
    if body.keys().any(|key| {
        !matches!(
            key.as_str(),
            "title" | "pinned" | "archivedAt" | "pinnedMessageId" | "snoozedUntil" | "link"
        )
    }) {
        return error(StatusCode::BAD_REQUEST, "unsupported thread setting");
    }
    let title = body.get("title").and_then(Value::as_str);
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

    let history = &writes
        .app
        .snapshot_history
        .as_ref()
        .expect("stored workspace")
        .history;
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
    let active = bot["threadId"].as_str().expect("selected thread");
    let mirror_pin = active == thread && message_pin.is_some();
    let plan = if let Some(archive) = archive {
        edit = edit.with_archive(archive);
        let Some(plan) = MainProjection::read(lease, id, active, |_, tasks| {
            let target = tasks.iter_mut().find(|task| task["threadId"] == thread)?;
            edit.apply(target.as_object_mut()?);
            Some(())
        }) else {
            return failed();
        };
        Some(plan)
    } else {
        None
    };
    let Ok(Some(page)) = history.page(active, DEFAULT_PAGE, history::Anchor::Latest) else {
        return failed();
    };
    let stored_title = match edit.save(
        lease,
        id,
        thread,
        plan.as_ref().and_then(|plan| plan.kept.as_deref()),
    ) {
        Ok(title) => title,
        Err(cause) => {
            eprintln!("fixture conversation edit failed: {cause}");
            return failed();
        }
    };
    let task = &mut bot["tasks"][index];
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
    let mut response = settings(bot);
    response["messages"] = Value::Array(page.messages);
    response["activeLeafId"] = json!(page.active_leaf_id);
    response["hasMore"] = json!(page.has_more);
    let whole = settings(bot);
    let mut changed = whole.clone();
    let changed_task = whole["tasks"][index].clone();
    changed["tasks"] = json!([changed_task]);
    workspace.publish_thread_change(&mut state, changed, whole);
    let mut output = json!({ "bot": response, "task": result });
    if matches!(peer, FixturePeer::Companion) {
        scrub(&mut output);
    }
    Json(output).into_response()
}

fn failed() -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "couldn't change that conversation",
    )
}
