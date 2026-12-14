use super::{
    TaskWrites, error,
    history::ReadPosition,
    publish_read_notifications,
    selection::{INVALID_MAIN, choose_main, settings},
};
use crate::desktop::FixturePeer;
use crate::workspace::{
    fixture_turn::{is_task_id, unpinned_client_refusal},
    projection::is_open,
};
use axum::extract::{FromRequest, Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, body::Bytes};
use omb_backend::{
    companion::direct::origin::{CompanionThreadRead, scrub},
    registry::BotReadChange,
    workspace_lease::WorkspaceLease,
};
use serde_json::{Value, json};

pub(super) async fn mark(
    State(writes): State<TaskWrites>,
    Path(bot): Path<String>,
    request: Request,
) -> Response {
    let peer = if request.extensions().get::<CompanionThreadRead>().is_some() {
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
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        match serde_json::from_str(&String::from_utf8_lossy(&bytes)) {
            Ok(body) => body,
            Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON body"),
        }
    };
    let Ok(permit) = writes.pending.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        writes
            .live
            .with_read_mark_lease(&writes.lease, |lease| {
                persist(&writes, lease, &bot, body, peer)
            })
            .unwrap_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())
    })
    .await
    .unwrap_or_else(|_| failed())
}

pub(super) async fn patch_bot(
    State(writes): State<TaskWrites>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    if let Err(refusal) = writes
        .app
        .desktop
        .authorize_fixture_write(request.headers())
    {
        return crate::protocol::refusal_response(refusal);
    }
    let Ok(Json(body)) = Json::<Value>::from_request(request, &()).await else {
        return error(StatusCode::BAD_REQUEST, "fixture requires an unread mark");
    };
    let patch = match body
        .as_object()
        .filter(|fields| fields.len() == 1)
        .and_then(|fields| fields.get("mainThreadChoice"))
    {
        Some(Value::Null) => BotPatch::Main(None),
        Some(Value::String(thread)) => BotPatch::Main(Some(thread.clone())),
        Some(_) => return error(INVALID_MAIN.0, INVALID_MAIN.1),
        None => match serde_json::from_value::<ManualMark>(body) {
            Ok(mark) => BotPatch::Unread(mark.unread),
            Err(_) => return error(StatusCode::BAD_REQUEST, "fixture requires an unread mark"),
        },
    };
    let Ok(permit) = writes.pending.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        writes
            .live
            .with_write_lease(&writes.lease, |lease| {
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
                let unread = match patch {
                    BotPatch::Main(choice) => {
                        let response = match choose_main(lease, bot, id.as_str(), choice.as_deref())
                        {
                            Ok(bot) => bot,
                            Err((status, message)) => return error(status, message),
                        };
                        workspace.publish(&mut state, response.clone());
                        return wire_reply(response, FixturePeer::Local);
                    }
                    BotPatch::Unread(unread) => unread,
                };
                let Some(thread) = manual_mark_target(bot, unread) else {
                    return wire_reply(settings(bot), FixturePeer::Local);
                };
                let thread = thread.to_owned();
                let hold;
                let change = if unread {
                    let history = &writes
                        .app
                        .snapshot_history
                        .as_ref()
                        .expect("stored workspace")
                        .history;
                    hold = match history.held_from(&thread) {
                        Ok(position) => position,
                        Err(_) => return failed(),
                    };
                    BotReadChange::Hold(&hold)
                } else {
                    BotReadChange::Read(None)
                };
                let Ok(changed) = super::apply_thread_read(lease, bot, &thread, change) else {
                    return failed();
                };
                let bot = settings(bot);
                if changed {
                    workspace.publish(&mut state, bot.clone());
                }
                wire_reply(bot, FixturePeer::Local)
            })
            .unwrap_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())
    })
    .await
    .unwrap_or_else(|_| failed())
}

fn manual_mark_target(bot: &Value, unread: bool) -> Option<&str> {
    let selected = bot["threadId"].as_str().expect("selected thread");
    if !unread {
        return Some(selected);
    }
    let tasks = bot["tasks"].as_array().expect("projected tasks");
    if tasks
        .iter()
        .any(|task| task["threadId"] == selected && is_open(task))
    {
        return Some(selected);
    }
    let main = bot["mainThreadId"].as_str()?;
    tasks
        .iter()
        .any(|task| task["threadId"] == main && is_open(task))
        .then_some(main)
}

enum BotPatch {
    Main(Option<String>),
    Unread(bool),
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ManualMark {
    unread: bool,
}

fn persist(
    writes: &TaskWrites,
    lease: &WorkspaceLease,
    id: &str,
    body: Value,
    peer: FixturePeer,
) -> Response {
    let workspace = &writes.app.workspace;
    let history = &writes
        .app
        .snapshot_history
        .as_ref()
        .expect("stored workspace")
        .history;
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
    let cursor = match history.read_position(&thread, held) {
        Ok(ReadPosition::Held) => return wire_reply(settings(bot), peer),
        Ok(ReadPosition::Through(cursor)) => cursor,
        Err(_) => return failed(),
    };
    let Ok(changed) =
        super::apply_thread_read(lease, bot, &thread, BotReadChange::Read(cursor.as_deref()))
    else {
        return failed();
    };
    let bot = settings(bot);
    let notifications = publish_read_notifications(workspace, &mut state, lease, &thread);
    if changed {
        workspace.publish(&mut state, bot.clone());
    }
    if let Err(cause) = notifications {
        eprintln!("fixture notification read failed: {cause}");
        return failed();
    }
    wire_reply(bot, peer)
}

fn wire_reply(mut bot: Value, peer: FixturePeer) -> Response {
    if matches!(peer, FixturePeer::Companion) {
        scrub(&mut bot);
    }
    Json(json!({"bot": bot})).into_response()
}

fn failed() -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "couldn't mark that conversation read",
    )
}
