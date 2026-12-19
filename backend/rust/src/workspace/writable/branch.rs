use super::{ConversationWrites, Gate, error, publish_selected_branch};
use crate::{
    desktop::FixturePeer,
    workspace::{
        history::{BranchSelection, History},
        turn_target::task_thread,
        writable::{is_task_id, unpinned_client_refusal},
    },
};
use axum::{
    Json,
    body::Bytes,
    extract::{FromRequest, Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
#[cfg(feature = "companion-direct")]
use omb_backend::companion::direct::origin::CompanionBranch;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};

pub(super) async fn select(
    State(writes): State<ConversationWrites>,
    Path(bot): Path<String>,
    request: Request,
) -> Response {
    #[cfg(feature = "companion-direct")]
    let companion = request.extensions().get::<CompanionBranch>().is_some();
    #[cfg(not(feature = "companion-direct"))]
    let companion = false;
    let peer = if companion {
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
    let Some(permit) = writes.slot() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        writes
            .with_lease(Gate::Write, |lease| {
                persist(&writes, lease, &bot, peer, &body)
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
    peer: FixturePeer,
    body: &serde_json::Map<String, Value>,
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
    let tasks = bot["tasks"].as_array().expect("projected tasks");
    let requested = match body.get("threadId") {
        None => {
            if let Some(refusal) = unpinned_client_refusal(&peer, tasks.len()) {
                return refusal;
            }
            None
        }
        Some(Value::String(thread)) if is_task_id(thread) => Some(thread.clone()),
        _ => return error(StatusCode::BAD_REQUEST, "threadId must be a task id"),
    };
    let Ok(thread) = task_thread(bot, requested) else {
        return error(StatusCode::NOT_FOUND, "no such task");
    };
    let index = tasks
        .iter()
        .position(|task| task["threadId"] == thread)
        .expect("resolved task");
    if tasks[index]["busy"] == true {
        return busy();
    }
    let Some(message) = body.get("messageId").and_then(Value::as_str) else {
        return error(StatusCode::NOT_FOUND, "no such message");
    };
    let save = || History::select_branch(lease, id, &thread, message);
    #[cfg(feature = "contract-fixture")]
    let saved = match &writes.live {
        Some(live) => live.unless_preparing(&thread, save),
        None => Some(save()),
    };
    #[cfg(not(feature = "contract-fixture"))]
    let saved = Some(save());
    let Some(saved) = saved else {
        return busy();
    };
    let leaf = match saved {
        Ok(BranchSelection::Selected(leaf)) => leaf,
        Ok(BranchSelection::Missing) => return error(StatusCode::NOT_FOUND, "no such message"),
        Err(cause) => {
            eprintln!("fixture branch selection failed: {cause}");
            return failed();
        }
    };
    publish_selected_branch(workspace, &mut state, id, &thread, &leaf);
    (StatusCode::OK, Json(json!({ "activeLeafId": leaf }))).into_response()
}

fn busy() -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": "the thread is working — stop it before switching versions",
            "errorKey": "serverError.chat.busyVersion",
        })),
    )
        .into_response()
}

fn failed() -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "couldn't switch that conversation version",
    )
}
