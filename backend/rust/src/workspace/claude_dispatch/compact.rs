//! `POST /api/bots/{id}/compact` where the engine does it: a Codex conversation on the app-server its last turn left
//! running. Every other case Node serves with a summary of its own, which is not ported, and is refused with nothing
//! written.
use super::{
    ConversationWrites, Dispatch, RunningTurn, Settling, TurnTarget, bot_turn_refusal, codex_turn,
    hold_message, interrupt_body, unpinned_client_refusal,
};
use axum::{
    Json,
    extract::{Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, OnceLock, atomic::AtomicBool};
use uuid::Uuid;

fn not_ported() -> Response {
    let error = "Compacting this conversation is not available here yet.";
    (StatusCode::NOT_IMPLEMENTED, Json(json!({"error": error}))).into_response()
}

fn accepted(thread: &str) -> Response {
    (
        StatusCode::ACCEPTED,
        Json(json!({"ok": true, "threadId": thread})),
    )
        .into_response()
}

pub(super) async fn compact(
    State((dispatch, conversations)): State<(Dispatch, ConversationWrites)>,
    Path(bot): Path<String>,
    request: Request,
) -> Response {
    let peer = match conversations.peer(request.headers(), false) {
        Ok(peer) => peer,
        Err(refusal) => return crate::protocol::refusal_response(refusal),
    };
    let body = match interrupt_body(request, 8192).await {
        Ok(body) => body,
        Err(refusal) => return *refusal,
    };
    let asked = match &body["threadId"] {
        Value::Null => None,
        Value::String(thread) => Some(thread.clone()),
        _ => return not_ported(),
    };
    let held = conversations.writable.lease.clone().lock_owned().await;
    let Some(row) = conversations
        .app
        .workspace
        .state
        .lock()
        .expect("workspace lock")
        .snapshot["bots"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["id"] == bot)
        .cloned()
    else {
        return (StatusCode::NOT_FOUND, Json(json!({"error": "no such bot"}))).into_response();
    };
    let tasks = row["tasks"].as_array().expect("projected tasks");
    if asked.is_none()
        && let Some(refusal) = unpinned_client_refusal(&peer, tasks.len())
    {
        return refusal;
    }
    let thread = asked.unwrap_or_else(|| row["threadId"].as_str().unwrap_or_default().to_owned());
    let Some(task) = tasks
        .iter()
        .find(|task| task["threadId"] == thread.as_str())
    else {
        return not_ported();
    };
    let Some(instance) = resumable(&conversations, &held, &row, task, &thread) else {
        return not_ported();
    };
    let turn_id = Uuid::new_v4().to_string();
    let Some((active, stopped, steering)) = dispatch.active.register(&bot, &thread, &turn_id)
    else {
        return not_ported();
    };
    // Nothing can be steered into a compaction: with no receiver a message sent meanwhile is queued.
    drop(steering);
    // Node's `compactOnly` turn has no person's line, so it is bound to no request and no runner.
    let turn = Arc::new(RunningTurn {
        conversations: conversations.clone(),
        target: TurnTarget {
            bot_id: bot.clone(),
            thread: thread.clone(),
        },
        request_id: String::new(),
        turn_id,
        created_at: String::new(),
        queue_ids: Vec::new(),
        left_question: AtomicBool::new(false),
        credentials: Mutex::default(),
        billing: OnceLock::new(),
        answer: Mutex::default(),
        cut: AtomicBool::new(false),
        driver: OnceLock::new(),
        reason: Mutex::default(),
        interrupted: Mutex::default(),
    });
    {
        let mut state = conversations
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |at| u64::try_from(at.as_millis()).unwrap_or(0));
        turn.set_activity(&mut state, Some(&json!(now)));
    }
    let data_dir = held.configured_directory().to_path_buf();
    drop(held);
    let settling = Settling::begin();
    let mut stopping = conversations.app.stopping.clone();
    let answer = accepted(&thread);
    tokio::spawn(async move {
        let stop = async move {
            tokio::select! {
                _ = stopped => (),
                _ = stopping.changed() => (),
            }
        };
        let compacted = codex_turn::compact(&instance, &turn.target.thread, &data_dir, stop).await;
        if let Err(why) = compacted {
            eprintln!("Claude dispatch: the engine did not compact: {why}");
        }
        let owner = turn.clone();
        let written = tokio::task::spawn_blocking(move || settle(&owner, compacted)).await;
        if !matches!(written, Ok(Ok(()))) {
            eprintln!("Claude dispatch: could not record the compaction");
        }
        active.finish(true);
        drop(settling);
        let (bot, thread) = (turn.target.bot_id.clone(), turn.target.thread.clone());
        let conversations = turn.conversations.clone();
        let _ =
            tokio::task::spawn_blocking(move || dispatch.start_next(conversations, &bot, &thread))
                .await;
    });
    answer
}

/// The instance whose kept process holds the session this conversation's next turn would carry on. Anything that would
/// make that turn rebuild from the transcript, or that changed since the last one, is left to Node's own summary.
fn resumable(
    conversations: &ConversationWrites,
    held: &WorkspaceLease,
    bot: &Value,
    task: &Value,
    thread: &str,
) -> Option<String> {
    let id = bot["id"].as_str()?;
    let selection = match &task["modelSelection"] {
        Value::Null => &bot["modelSelection"],
        own => own,
    };
    let instance = selection["instanceId"].as_str()?;
    let kept = codex_turn::held(thread)
        .into_iter()
        .find(|kept| kept.instance == instance)?;
    let same_folder = |folder: &Value| {
        folder
            .as_str()
            .is_none_or(|folder| folder.is_empty() || folder == kept.cwd)
    };
    let latest = conversations
        .history
        .full(thread)
        .ok()?
        .active_branch()
        .pop()?;
    (selection["model"].as_str() == kept.model.as_deref()
        && task["resumeCursors"][instance] == kept.native.as_str()
        && task["lastInstanceId"] == instance
        && task["rewound"] != true
        && same_folder(&bot["cwd"])
        && same_folder(&task["cwd"])
        && latest["kind"] != "compaction"
        && codex_turn::settings_unchanged(held, thread)
        && matches!(bot_turn_refusal(held, id), Ok(None))
        && matches!(
            hold_message(&conversations.app.workspace, held, id),
            Ok(None)
        ))
    .then(|| instance.to_owned())
}

/// Node's row and task fields after its engine compacted a session.
fn settle(turn: &RunningTurn, compacted: Result<(), &'static str>) -> std::io::Result<()> {
    let held = turn.conversations.writable.lease.blocking_lock();
    held.ensure_current()?;
    let (bot, thread) = (&turn.target.bot_id, &turn.target.thread);
    let done = compacted.is_ok();
    let row = done.then(|| {
        turn.conversations.writable.messages.append_activity(
            &held,
            thread,
            json!({"kind": "compaction", "engineCompaction": true}),
        )
    });
    let usage = done
        .then(|| omb_backend::registry::forget_bot_thread_context_in(&held, bot, thread))
        .transpose()?;
    if let Some(usage) = usage.filter(|usage| !usage.is_null()) {
        turn.show_task_fields(
            bot,
            thread,
            &serde_json::Map::from_iter([("usage".into(), usage)]),
        );
    }
    let row = row.transpose()?;
    let mut state = turn
        .conversations
        .app
        .workspace
        .state
        .lock()
        .expect("workspace lock");
    turn.set_activity(&mut state, None);
    if let Some(row) = &row {
        turn.message(&mut state, "message", row, row);
    }
    Ok(())
}
