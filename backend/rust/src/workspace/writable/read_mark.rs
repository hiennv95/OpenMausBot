use super::{
    ConversationWrites, Gate, error, is_task_id, publish_read_notifications, publish_task_change,
    settings, unpinned_client_refusal,
};
use crate::desktop::FixturePeer;
use crate::workspace::history::ReadPosition;
use axum::extract::{FromRequest, Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, body::Bytes};
use omb_backend::{companion::scrub, registry::BotReadChange, workspace_lease::WorkspaceLease};
use serde_json::{Value, json};

pub(super) async fn mark(
    State(writes): State<ConversationWrites>,
    Path(bot): Path<String>,
    request: Request,
) -> Response {
    #[cfg(feature = "contract-fixture")]
    let companion = request
        .extensions()
        .get::<omb_backend::companion::direct::origin::CompanionThreadRead>()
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
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        match serde_json::from_str(&String::from_utf8_lossy(&bytes)) {
            Ok(body) => body,
            Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON body"),
        }
    };
    let Some(slot) = writes.slot() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        writes
            .with_lease(Gate::ReadMark, |lease| {
                persist(&writes, lease, &bot, body, peer)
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
    body: Value,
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
        return error(StatusCode::NOT_FOUND, "no such bot");
    };
    let thread = match body.get("threadId") {
        None => {
            let task_count = bot["tasks"].as_array().expect("projected tasks").len();
            if let Some(refusal) = unpinned_client_refusal(&peer, task_count) {
                return refusal;
            }
            bot["threadId"].as_str().expect("selected thread")
        }
        Some(Value::String(thread)) if is_task_id(thread) => thread,
        _ => return error(StatusCode::BAD_REQUEST, "threadId must be a task id"),
    }
    .to_owned();
    let tasks = bot["tasks"].as_array_mut().expect("projected tasks");
    let Some(task) = tasks.iter_mut().find(|task| task["threadId"] == thread) else {
        return error(StatusCode::NOT_FOUND, "no such task");
    };
    let held = task["heldUnread"]
        .as_str()
        .filter(|_| body["reason"] == "seen");
    let cursor = match writes.history.read_position(&thread, held) {
        Ok(ReadPosition::Held) => return wire_reply(settings(bot), peer),
        Ok(ReadPosition::Through(cursor)) => cursor,
        Err(_) => return failed(),
    };
    writes.followers.seen(lease, &thread);
    let Ok(changed) =
        writes
            .writable
            .change_read(lease, bot, &thread, BotReadChange::Read(cursor.as_deref()))
    else {
        return failed();
    };
    let bot = settings(bot);
    if changed {
        publish_task_change(workspace, &mut state, &bot, &thread);
    }
    let notifications = publish_read_notifications(
        workspace,
        &mut state,
        writes.writable.messages(),
        lease,
        &thread,
    );
    if changed {
        workspace.publish(&mut state, bot.clone());
    }
    if let Err(cause) = notifications {
        eprintln!("notification read failed: {cause}");
        return failed();
    }
    wire_reply(bot, peer)
}

pub(in crate::workspace) fn wire_reply(mut bot: Value, peer: FixturePeer) -> Response {
    if matches!(peer, FixturePeer::Companion) {
        scrub(&mut bot);
    }
    Json(json!({"bot": bot})).into_response()
}

pub(in crate::workspace) fn failed() -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "couldn't mark that conversation read",
    )
}
