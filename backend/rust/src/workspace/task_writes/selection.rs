use super::{TaskWrites, error, history, publish_read_notifications};
use crate::workspace::{
    DEFAULT_PAGE, SNAPSHOT_TAIL, message_limit,
    projection::{MainProjection, is_open, mirror_active_task},
    snapshot_cache::limit_messages,
};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use omb_backend::registry::{select_bot_thread, set_bot_main_thread};
use omb_backend::workspace_lease::WorkspaceLease;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
pub(super) struct SelectionQuery {
    messages: Option<String>,
    seen: Option<String>,
}

enum ReplyPage {
    Settings,
    Full,
    Limit(usize),
}

pub(super) async fn switch(
    State(writes): State<TaskWrites>,
    Path((id, thread)): Path<(String, String)>,
    Query(query): Query<SelectionQuery>,
    headers: HeaderMap,
) -> Response {
    if let Err(refusal) = writes.app.desktop.authorize_fixture_write(&headers) {
        return crate::protocol::refusal_response(refusal);
    }
    let Ok(permit) = writes.pending.clone().try_acquire_owned() else {
        return busy();
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        writes
            .live
            .with_write_lease(&writes.lease, |lease| {
                persist_switch(&writes, lease, &id, &thread, &query)
            })
            .unwrap_or_else(busy)
    })
    .await
    .unwrap_or_else(|_| failed())
}

fn persist_switch(
    writes: &TaskWrites,
    lease: &WorkspaceLease,
    id: &str,
    thread: &str,
    query: &SelectionQuery,
) -> Response {
    let workspace = &writes.app.workspace;
    let mut state = workspace.state.lock().expect("workspace lock");
    let (mut bot, changed, reply) = {
        let Some(bot) = state.snapshot["bots"]
            .as_array()
            .expect("projected bots")
            .iter()
            .find(|bot| bot["id"] == id)
        else {
            return error(StatusCode::NOT_FOUND, "no such bot");
        };
        let reply = match query.messages.as_deref() {
            None => ReplyPage::Full,
            Some("0") => ReplyPage::Settings,
            Some(raw) => match message_limit(raw) {
                Some(limit) => ReplyPage::Limit(limit),
                None => {
                    return error(
                        StatusCode::BAD_REQUEST,
                        "messages must be a non-negative whole number",
                    );
                }
            },
        };
        if !bot["tasks"]
            .as_array()
            .expect("projected tasks")
            .iter()
            .any(|task| task["threadId"] == thread)
        {
            return error(StatusCode::NOT_FOUND, "no such task");
        };
        let mut shown = limit_messages(bot, 0);
        shown["threadId"] = json!(thread);
        mirror_active_task(&mut shown);
        (shown, bot["threadId"] != thread, reply)
    };
    let history = &writes
        .app
        .snapshot_history
        .as_ref()
        .expect("stored workspace")
        .history;
    let window = match reply {
        ReplyPage::Limit(limit) => limit.max(DEFAULT_PAGE),
        _ => DEFAULT_PAGE,
    };
    let Ok(Some(page)) = history.page(thread, window, history::Anchor::Latest) else {
        return failed();
    };
    bot["messages"] = Value::Array(page.messages);
    bot["hasMore"] = json!(page.has_more);
    bot["activeLeafId"] = json!(page.active_leaf_id);
    let snapshot = limit_messages(&bot, SNAPSHOT_TAIL);
    let event = if changed {
        limit_messages(&bot, DEFAULT_PAGE)
    } else {
        settings(&bot)
    };
    let response = match reply {
        ReplyPage::Settings => settings(&bot),
        ReplyPage::Limit(limit) => limit_messages(&bot, limit),
        ReplyPage::Full => {
            let Ok(full) = history.full(thread) else {
                return failed();
            };
            let mut full_bot = settings(&bot);
            full_bot["messages"] = Value::Array(full.messages);
            full_bot["activeLeafId"] = json!(full.active_leaf_id);
            full_bot
        }
    };
    let main = bot["mainThreadId"].as_str().expect("projected main thread");
    if let Err(cause) = select_bot_thread(lease, id, thread, main) {
        eprintln!("fixture thread selection failed: {cause}");
        return failed();
    }
    let stored = state.snapshot["bots"]
        .as_array_mut()
        .expect("projected bots")
        .iter_mut()
        .find(|bot| bot["id"] == id)
        .expect("bot stable under lease");
    *stored = snapshot;
    workspace.publish(&mut state, event);
    if query.seen.as_deref() != Some("0")
        && let Err(cause) = publish_read_notifications(workspace, &mut state, lease, thread)
    {
        eprintln!("fixture notification read failed: {cause}");
        return failed();
    }
    drop(state);
    Json(json!({"bot": response})).into_response()
}

pub(super) fn choose_main(
    lease: &WorkspaceLease,
    bot: &mut Value,
    id: &str,
    choice: Option<&str>,
) -> Result<Value, (StatusCode, &'static str)> {
    if choice.is_some_and(|id| {
        !bot["tasks"]
            .as_array()
            .expect("projected tasks")
            .iter()
            .any(|task| task["threadId"] == id && is_open(task))
    }) {
        return Err(INVALID_MAIN);
    }
    let active = bot["threadId"].as_str().expect("selected thread");
    let Some(plan) = MainProjection::read(lease, id, active, |record, _| {
        record.remove("mainThreadKept");
        if let Some(thread) = choice {
            record.insert("mainThreadChoice".into(), json!(thread));
        } else {
            record.remove("mainThreadChoice");
        }
        Some(())
    }) else {
        return Err(MAIN_SAVE_FAILED);
    };
    if let Err(cause) = set_bot_main_thread(lease, id, choice) {
        eprintln!("fixture main conversation save failed: {cause}");
        return Err(MAIN_SAVE_FAILED);
    }
    plan.apply(bot);
    Ok(settings(bot))
}

pub(super) const INVALID_MAIN: (StatusCode, &str) = (
    StatusCode::BAD_REQUEST,
    "mainThreadChoice must be one of this bot's conversations",
);

const MAIN_SAVE_FAILED: (StatusCode, &str) = (
    StatusCode::INTERNAL_SERVER_ERROR,
    "couldn't change the main conversation",
);

pub(super) fn settings(bot: &Value) -> Value {
    let mut shown = limit_messages(bot, 0);
    let fields = shown.as_object_mut().expect("projected bot");
    for field in ["messages", "hasMore", "activeLeafId"] {
        fields.remove(field);
    }
    shown
}

fn failed() -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "couldn't switch that conversation",
    )
}

fn busy() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "workspace write in progress",
    )
}
