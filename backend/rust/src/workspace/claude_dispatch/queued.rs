use super::{
    Dispatch,
    steer::{SteerRequest, SteerSource, missing_queued, still_queued},
};
use crate::desktop::{FixturePeer, Refusal};
use crate::workspace::{
    companion_queue_id,
    history::{History, QueueCancellation},
    turn_target::{dispatch_unavailable, interrupt_body, task_thread},
    writable::{ConversationWrites, error, is_task_id, unpinned_client_refusal},
};
use axum::{
    Json,
    extract::{Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
#[cfg(feature = "companion-direct")]
use omb_backend::companion::direct::origin::CompanionQueue;
use serde_json::{Value, json};
use tokio::sync::{OwnedSemaphorePermit, oneshot};

struct QueuedTarget {
    peer: FixturePeer,
    thread: String,
    local: bool,
    _slot: OwnedSemaphorePermit,
}

pub(super) async fn cancel(
    State((_, conversations)): State<(Dispatch, ConversationWrites)>,
    Path((bot, queue)): Path<(String, String)>,
    request: Request,
) -> Response {
    let target = match queued_target(&conversations, &bot, &queue, request).await {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let held = conversations.writable.lease.clone().lock_owned().await;
    tokio::task::spawn_blocking(move || {
        let QueuedTarget {
            peer,
            thread,
            _slot,
            ..
        } = target;
        match History::cancel_followup(&held, &bot, &thread, &queue, peer) {
            Ok(QueueCancellation::Removed) => {}
            Ok(QueueCancellation::Missing) => return missing_queued(),
            Ok(QueueCancellation::Private) => {
                return crate::protocol::refusal_response(Refusal::InvalidCompanion);
            }
            Err(cause) => {
                eprintln!("Claude dispatch: could not cancel the queued message: {cause}");
                return dispatch_unavailable();
            }
        }
        conversations.app.workspace.change_queue(&thread, |items| {
            items.retain(|item| item["queueId"] != queue)
        });
        Json(json!({ "ok": true })).into_response()
    })
    .await
    .unwrap_or_else(|_| dispatch_unavailable())
}

pub(super) async fn steer(
    State((dispatch, conversations)): State<(Dispatch, ConversationWrites)>,
    Path((bot, queue)): Path<(String, String)>,
    request: Request,
) -> Response {
    let target = match queued_target(&conversations, &bot, &queue, request).await {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    if let Some(requests) = dispatch.active.steer_sender(&bot, &target.thread) {
        let (response, answer) = oneshot::channel();
        let request = SteerRequest {
            source: SteerSource::Queued(queue.clone()),
            peer: target.peer,
            response,
        };
        if requests.send(request).await.is_ok()
            && let Ok(answer) = answer.await
        {
            return answer;
        }
    }
    let waiting = {
        let state = conversations
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock");
        state.snapshot["botQueuedMessages"][&target.thread]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["queueId"] == queue.as_str()))
    };
    if !waiting {
        return missing_queued();
    }
    let response = still_queued(&target.thread);
    {
        let _held = conversations.writable.lease.clone().lock_owned().await;
        let workspace = &conversations.app.workspace;
        let mut taken = Vec::new();
        workspace.change_queue(&target.thread, |items| taken = std::mem::take(items));
        workspace.change_queue(&target.thread, |items| *items = taken);
    }
    if target.local {
        let thread = target.thread;
        tokio::task::spawn_blocking(move || dispatch.start_next(conversations, &bot, &thread));
    }
    response
}

async fn queued_target(
    conversations: &ConversationWrites,
    bot: &str,
    queue: &str,
    request: Request,
) -> Result<QueuedTarget, Box<Response>> {
    let peer = conversations
        .peer(request.headers(), paired_queue(&request))
        .map_err(crate::protocol::refusal_response)?;
    let slot = conversations.slot().ok_or_else(|| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "workspace write in progress",
        )
    })?;
    let body = interrupt_body(request, 8192).await?;
    let requested = body.get("threadId");
    if !is_task_id(queue) {
        return Err(missing_queued().into());
    }
    let (thread, local) = {
        let state = conversations
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock");
        let stored = state.snapshot["bots"]
            .as_array()
            .expect("projected bots")
            .iter()
            .find(|candidate| candidate["id"] == bot);
        let tasks = stored.map_or(0, |stored| {
            stored["tasks"].as_array().expect("projected tasks").len()
        });
        if requested.is_none()
            && let Some(refusal) = unpinned_client_refusal(&peer, tasks)
        {
            return Err(refusal.into());
        }
        let Some(stored) = stored else {
            return Err(error(StatusCode::NOT_FOUND, "no such bot").into());
        };
        let requested = match requested {
            None => None,
            Some(Value::String(thread)) if is_task_id(thread) => Some(thread.clone()),
            Some(_) => {
                return Err(error(StatusCode::BAD_REQUEST, "threadId must be a task id").into());
            }
        };
        let Ok(thread) = task_thread(stored, requested) else {
            return Err(error(StatusCode::NOT_FOUND, "no such task").into());
        };
        let local = stored["tasks"]
            .as_array()
            .expect("projected tasks")
            .iter()
            .any(|task| task["threadId"] == thread && task["botApi"] != true);
        (thread, local)
    };
    if matches!(peer, FixturePeer::Companion) && !companion_queue_id(queue) {
        return Err(crate::protocol::refusal_response(Refusal::InvalidCompanion).into());
    }
    Ok(QueuedTarget {
        peer,
        thread,
        local,
        _slot: slot,
    })
}

fn paired_queue(request: &Request) -> bool {
    #[cfg(feature = "companion-direct")]
    return request.extensions().get::<CompanionQueue>().is_some();
    #[cfg(not(feature = "companion-direct"))]
    {
        let _ = request;
        false
    }
}
