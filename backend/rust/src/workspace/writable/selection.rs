use super::{ConversationWrites, Gate, error, publish_read_notifications, settings};
use crate::workspace::{
    DEFAULT_PAGE, SNAPSHOT_TAIL, history, message_limit, projection::mirror_active_task,
    snapshot_cache::limit_messages,
};
use axum::Json;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use omb_backend::registry::select_bot_thread;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};

enum ReplyPage {
    Settings,
    Full,
    Limit(usize),
}

pub(super) async fn switch(
    State(writes): State<ConversationWrites>,
    Path((id, thread)): Path<(String, String)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    if let Err(refusal) = writes.app.desktop.authorize_write(&headers) {
        return crate::protocol::refusal_response(refusal);
    }
    let Some(permit) = writes.slot() else {
        return busy();
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        writes
            .with_lease(Gate::Write, |lease| {
                persist_switch(&writes, lease, &id, &thread, query.as_deref())
            })
            .unwrap_or_else(busy)
    })
    .await
    .unwrap_or_else(|_| failed())
}

fn persist_switch(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    id: &str,
    thread: &str,
    query: Option<&str>,
) -> Response {
    let params = url::form_urlencoded::parse(query.unwrap_or_default().as_bytes());
    let first = |key: &str| {
        params
            .clone()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    };
    let messages = first("messages");
    let seen = first("seen");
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
        let reply = match messages.as_deref() {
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
    let history = &writes.history;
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
    let save = || select_bot_thread(lease, id, thread, main);
    let saved = match writes.writable.stored() {
        Some(mut stored) => stored.select(id, thread, main, save),
        None => save(),
    };
    if let Err(cause) = saved {
        eprintln!("thread selection failed: {cause}");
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
    if seen.as_deref() != Some("0") {
        writes.followers.seen(lease, thread);
        if let Err(cause) = publish_read_notifications(
            workspace,
            &mut state,
            writes.writable.messages(),
            lease,
            thread,
        ) {
            eprintln!("notification read failed: {cause}");
            return failed();
        }
    }
    drop(state);
    Json(json!({"bot": response})).into_response()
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
