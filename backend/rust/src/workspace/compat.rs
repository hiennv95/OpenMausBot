use super::history::History;
use super::inbox::{self, DurableInbox, Line, LineKind, SharedInbox};
use super::{FixturePeer, FixtureRouter, fixture_reader};
use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Extension, Json, Router};
use omb_backend::companion::direct::origin::{CompanionDevice, CompanionRead};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::{Arc, Mutex};
use tokio::sync::Mutex as LeaseMutex;

const PUSH_BODY_MAX: usize = 32 * 1024;
const CONFIG_BODY_MAX: usize = 1024 * 1024;
const COMPAT_READ_MAX: usize = 1024 * 1024;
const INBOX_ROWS: usize = 200;
const ROW_TEXT_MAX: usize = 4_000;

#[derive(Clone)]
pub(super) struct Compat {
    app: FixtureRouter,
    data_dir: std::path::PathBuf,
    lease: Arc<LeaseMutex<WorkspaceLease>>,
    history: Arc<History>,
    push: Arc<Mutex<HashMap<String, Value>>>,
    inbox: SharedInbox,
}

impl Compat {
    pub(super) fn new(
        app: FixtureRouter,
        data_dir: std::path::PathBuf,
        lease: Arc<LeaseMutex<WorkspaceLease>>,
        history: Arc<History>,
    ) -> Self {
        let roster = {
            let state = app.workspace.state.lock().expect("workspace lock");
            inbox::Roster::new(
                state.snapshot["bots"].as_array().expect("projected bots"),
                state.snapshot["groups"]
                    .as_array()
                    .expect("projected groups"),
            )
        };
        let inbox = Arc::new(std::sync::RwLock::new(inbox::Inbox::load(
            &lease
                .try_lock()
                .expect("fixture startup owns workspace lease"),
            roster,
        )));
        Self {
            app,
            data_dir,
            lease,
            history,
            push: Arc::new(Mutex::new(HashMap::new())),
            inbox,
        }
    }
}

pub(super) fn router(compat: Compat) -> Router {
    let reads = inbox::router(
        compat.app.clone(),
        compat.history.clone(),
        compat.inbox.clone(),
    );
    let writes = Router::new()
        .route("/api/inbox/read-all", any(inbox_read_all))
        .route("/api/inbox/{id}/{action}", any(inbox_line))
        .route("/api/config", any(config))
        .route("/api/instances", any(instances))
        .route("/api/instances/hidden", any(instances_hidden))
        .route("/api/push/activity", any(push_activity))
        .route("/api/limit-resets", any(limit_resets))
        .route("/api/limit-resets/continue", any(limit_continue))
        .route("/api/limit-resets/after-reset", any(limit_after_reset))
        .route("/api/limit-resets/release", any(limit_release))
        .route("/api/live/call", any(live_call))
        .route("/api/live/call/end", any(live_call_end))
        .route("/api/live/session", any(live_session))
        .route_layer(axum::middleware::from_fn_with_state(
            compat.clone(),
            authorize_writes,
        ))
        .with_state(compat);
    reads.merge(writes)
}

async fn authorize_writes(
    State(compat): State<Compat>,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    let reads = matches!(
        *request.method(),
        axum::http::Method::GET | axum::http::Method::HEAD
    );
    if !reads
        && request.extensions().get::<CompanionRead>().is_none()
        && let Err(refusal) = compat
            .app
            .desktop
            .authorize_fixture_mutation(request.headers())
    {
        return crate::protocol::refusal_response(refusal);
    }
    next.run(request).await
}

fn peer(
    compat: &Compat,
    headers: &HeaderMap,
    companion: Option<Extension<CompanionRead>>,
) -> Fallible<FixturePeer> {
    fixture_reader(&compat.app, headers, companion)
        .map_err(|refusal| Box::new(crate::protocol::refusal_response(refusal)))
}

fn push_key(
    desktop: &crate::desktop::Desktop,
    reader: FixturePeer,
    headers: &HeaderMap,
    device: Option<Extension<CompanionDevice>>,
) -> Option<String> {
    if let Some(Extension(device)) = device {
        return Some(format!("companion:{}", device.id()));
    }
    if !matches!(reader, FixturePeer::Companion)
        || !matches!(
            desktop.authorize_fixture_read(headers),
            Ok(FixturePeer::Companion)
        )
    {
        return None;
    }
    headers
        .get("x-openmausbot-companion-device")
        .and_then(|value| value.to_str().ok())
        .filter(|device| {
            (1..=128).contains(&device.len())
                && device
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
        .map(|device| format!("companion:{device}"))
}

fn bad(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn bad_key(status: StatusCode, key: &str, message: &str) -> Response {
    (status, Json(json!({ "error": message, "errorKey": key }))).into_response()
}

type Fallible<T> = Result<T, Box<Response>>;

fn err(status: StatusCode, message: &str) -> Box<Response> {
    Box::new(bad(status, message))
}

fn err_key(status: StatusCode, key: &str, message: &str) -> Box<Response> {
    Box::new(bad_key(status, key, message))
}

fn clip_text(text: &str, max: usize) -> String {
    let value = text.trim();
    if value.encode_utf16().count() <= max {
        return value.to_owned();
    }
    let limit = max.saturating_sub(1);
    let mut kept = 0;
    let mut end = 0;
    for char in value.chars() {
        let width = char.len_utf16();
        if kept + width > limit {
            break;
        }
        kept += width;
        end += char.len_utf8();
    }
    format!("{}…", value[..end].trim_end())
}

fn is_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn push_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 120
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

struct InboxAsk {
    id: String,
    thread: String,
    bot_id: String,
    bot_name: String,
    title: String,
    group_id: Option<String>,
    text: String,
    at: u64,
    card: Value,
}

struct InboxBots {
    known: HashSet<String>,
    bot_of_thread: HashMap<String, (String, String)>,
    title_of_thread: HashMap<String, String>,
    group_of_thread: HashMap<String, String>,
}

fn inbox_bots(snapshot: &Map<String, Value>) -> InboxBots {
    let mut bots = InboxBots {
        known: HashSet::new(),
        bot_of_thread: HashMap::new(),
        title_of_thread: HashMap::new(),
        group_of_thread: HashMap::new(),
    };
    let empty = Vec::new();
    let items = snapshot
        .get("bots")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    for bot in items {
        let Some(id) = bot.get("id").and_then(Value::as_str) else {
            continue;
        };
        let name = bot
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let mut threads = Vec::new();
        for key in ["threadId", "mainThreadId"] {
            if let Some(thread) = bot.get(key).and_then(Value::as_str) {
                threads.push((thread.to_owned(), None));
            }
        }
        let no_tasks = Vec::new();
        let tasks = bot
            .get("tasks")
            .and_then(Value::as_array)
            .unwrap_or(&no_tasks);
        for task in tasks {
            let Some(thread) = task.get("threadId").and_then(Value::as_str) else {
                continue;
            };
            let title = task.get("title").and_then(Value::as_str).map(str::to_owned);
            threads.push((thread.to_owned(), title));
        }
        for (thread, title) in threads {
            bots.known.insert(thread.clone());
            bots.bot_of_thread
                .entry(thread.clone())
                .or_insert_with(|| (id.to_owned(), name.clone()));
            if let Some(title) = title {
                bots.title_of_thread.entry(thread).or_insert(title);
            }
        }
    }
    let no_groups = Vec::new();
    let groups = snapshot
        .get("groups")
        .and_then(Value::as_array)
        .unwrap_or(&no_groups);
    for group in groups {
        let name = group.get("name").and_then(Value::as_str).unwrap_or("");
        let mut threads = Vec::new();
        if let Some(thread) = group.get("threadId").and_then(Value::as_str) {
            threads.push((thread.to_owned(), None));
        }
        let no_tasks = Vec::new();
        let tasks = group
            .get("tasks")
            .and_then(Value::as_array)
            .unwrap_or(&no_tasks);
        for task in tasks {
            let Some(thread) = task.get("threadId").and_then(Value::as_str) else {
                continue;
            };
            let title = task.get("title").and_then(Value::as_str).map(str::to_owned);
            threads.push((thread.to_owned(), title));
        }
        let id = group.get("id").and_then(Value::as_str).unwrap_or("");
        for (thread, title) in threads {
            bots.known.insert(thread.clone());
            bots.group_of_thread
                .entry(thread.clone())
                .or_insert_with(|| id.to_owned());
            let title = title.unwrap_or_else(|| name.to_owned());
            bots.title_of_thread.entry(thread).or_insert(title);
        }
    }
    bots
}

fn line_row(line: &Line, bots: &InboxBots, answered: bool, latest: Option<&str>) -> Value {
    let done = line.done == Some(true) || (line.kind == LineKind::Message && answered);
    let done = done || (line.kind == LineKind::Result && line.seen == Some(true));
    let tab = if done { "done" } else { "info" };
    let title = bots
        .title_of_thread
        .get(&line.thread_id)
        .cloned()
        .unwrap_or_default();
    let mut origin = json!({
        "botId": line.bot_id,
        "threadId": line.thread_id,
        "title": title,
    });
    if let Some(group) = bots.group_of_thread.get(&line.thread_id) {
        origin["groupId"] = json!(group);
    }
    let focus = if line.kind == LineKind::Message {
        Some(line.id.as_str())
    } else {
        latest
    };
    if let Some(focus) = focus {
        origin["messageId"] = json!(focus);
    }
    let mut row = json!({
        "id": line.id,
        "kind": match line.kind {
            LineKind::Message => "message",
            LineKind::Result => "result",
            LineKind::Notice => "notice",
        },
        "tab": tab,
        "from": { "name": line.from, "botId": line.bot_id },
        "origin": origin,
        "text": clip_text(&line.text, ROW_TEXT_MAX),
        "at": line.at,
        "unread": line.seen != Some(true),
    });
    if line.kind == LineKind::Message {
        row["replies"] = json!(true);
    }
    if let Some(working) = line
        .working_for
        .as_ref()
        .filter(|working| is_id(&working.bot_id))
    {
        row["workingFor"] = json!({ "botId": working.bot_id, "name": working.name });
    }
    row
}

fn ask_row(ask: &InboxAsk, unread: bool) -> Value {
    let mut origin = json!({
        "botId": ask.bot_id,
        "threadId": ask.thread,
        "title": ask.title,
        "messageId": ask.id,
    });
    if let Some(group) = &ask.group_id {
        origin["groupId"] = json!(group);
    }
    json!({
        "id": ask.id,
        "kind": "ask",
        "tab": "needs-you",
        "from": { "name": ask.bot_name, "botId": ask.bot_id },
        "origin": origin,
        "text": ask.text,
        "at": ask.at,
        "unread": unread,
        "card": ask.card,
    })
}

fn ask_text(card: &Value) -> String {
    let subtitle = card.get("subtitle").and_then(Value::as_str).unwrap_or("");
    let title = card.get("title").and_then(Value::as_str).unwrap_or("");
    let text = if subtitle.is_empty() { title } else { subtitle };
    clip_text(text, ROW_TEXT_MAX)
}

#[cfg(test)]
fn counts_for_view(row: &Value) -> bool {
    if row.get("kind").and_then(Value::as_str) == Some("result") {
        return false;
    }
    let tab = row.get("tab").and_then(Value::as_str).unwrap_or("");
    tab == "needs-you" || (tab == "info" && row.get("unread") == Some(&Value::Bool(true)))
}

fn inbox_view(lines: Vec<Value>, asks: Vec<Value>) -> Value {
    let mut rows: Vec<Value> = lines.into_iter().chain(asks).collect();
    rows.sort_by(|a, b| {
        b.get("at")
            .and_then(Value::as_u64)
            .cmp(&a.get("at").and_then(Value::as_u64))
    });
    let mut active: Vec<Value> = Vec::new();
    let mut settled: Vec<Value> = Vec::new();
    for row in rows {
        if row.get("tab").and_then(Value::as_str) == Some("done") {
            settled.push(row);
        } else {
            active.push(row);
        }
    }
    active.extend(settled);
    active.truncate(INBOX_ROWS);
    json!({ "botId": null, "threadId": null, "rows": active, "anchor": null })
}

fn current_view(compat: &Compat) -> Fallible<(Value, Vec<String>)> {
    let snapshot = {
        let state = compat.app.workspace.state.lock().expect("workspace lock");
        (*state.snapshot).clone()
    };
    let bots = inbox_bots(&snapshot);
    let lease = compat.lease.try_lock().map_err(|_| {
        err(
            StatusCode::SERVICE_UNAVAILABLE,
            "workspace write in progress",
        )
    })?;
    let stored = DurableInbox::read(&lease).map_err(|_| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the inbox could not be read",
        )
    })?;
    let mut line_rows = Vec::new();
    if let Some(stored) = &stored {
        for line in stored.visible(|thread| bots.known.contains(thread)) {
            let answered = line.kind == LineKind::Message
                && compat
                    .history
                    .user_replied_after(
                        &line.thread_id,
                        line.at.as_u64().unwrap_or(0),
                        (line.until_reply == Some(true)).then_some(line.id.as_str()),
                    )
                    .unwrap_or(false);
            let latest = compat
                .history
                .latest_message_id(&line.thread_id)
                .unwrap_or(None);
            line_rows.push(line_row(line, &bots, answered, latest.as_deref()));
        }
    }
    let mut ask_rows = Vec::new();
    let mut ask_ids = Vec::new();
    let approvals = compat.history.open_approvals().unwrap_or_default();
    for (thread, message) in approvals {
        let Some((bot_id, bot_name)) = bots.bot_of_thread.get(&thread) else {
            continue;
        };
        let Some(id) = message.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(card) = message.get("card") else {
            continue;
        };
        if card.get("requestId").and_then(Value::as_str).is_none() {
            continue;
        }
        let title = bots
            .title_of_thread
            .get(&thread)
            .cloned()
            .unwrap_or_else(|| bot_name.clone());
        let at = message.get("at").and_then(Value::as_u64).unwrap_or(0);
        let unread = stored
            .as_ref()
            .is_none_or(|stored| !stored.seen_asks().contains(id));
        ask_rows.push(ask_row(
            &InboxAsk {
                id: id.to_owned(),
                thread: thread.clone(),
                bot_id: bot_id.clone(),
                bot_name: bot_name.clone(),
                title,
                group_id: bots.group_of_thread.get(&thread).cloned(),
                text: ask_text(card),
                at,
                card: card.clone(),
            },
            unread,
        ));
        ask_ids.push(id.to_owned());
    }
    Ok((inbox_view(line_rows, ask_rows), ask_ids))
}

fn shown_line(line: &Line, bots: &InboxBots) -> bool {
    line.guest.is_none() && bots.known.contains(&line.thread_id)
}

fn mutate_inbox(
    compat: &Compat,
    update: impl FnOnce(&mut DurableInbox, &[String], &InboxBots) -> Fallible<()>,
) -> Fallible<Value> {
    let snapshot = {
        let state = compat.app.workspace.state.lock().expect("workspace lock");
        (*state.snapshot).clone()
    };
    let bots = inbox_bots(&snapshot);
    let lease = compat.lease.try_lock().map_err(|_| {
        err(
            StatusCode::SERVICE_UNAVAILABLE,
            "workspace write in progress",
        )
    })?;
    let mut stored = DurableInbox::read(&lease)
        .map_err(|_| {
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the inbox could not be read",
            )
        })?
        .unwrap_or_else(DurableInbox::empty);
    let (_, asks) = current_view_locked(compat, &bots, &stored)?;
    update(&mut stored, &asks, &bots)?;
    stored.save_compat(&lease).map_err(|_| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the inbox could not be saved",
        )
    })?;
    compat
        .inbox
        .write()
        .expect("inbox lock")
        .replace_durable(stored);
    drop(lease);
    current_view(compat).map(|(view, _)| view)
}

fn current_view_locked(
    compat: &Compat,
    bots: &InboxBots,
    stored: &DurableInbox,
) -> Fallible<(Value, Vec<String>)> {
    let mut line_rows = Vec::new();
    for line in stored.visible(|thread| bots.known.contains(thread)) {
        let answered = line.kind == LineKind::Message
            && compat
                .history
                .user_replied_after(
                    &line.thread_id,
                    line.at.as_u64().unwrap_or(0),
                    (line.until_reply == Some(true)).then_some(line.id.as_str()),
                )
                .unwrap_or(false);
        let latest = compat
            .history
            .latest_message_id(&line.thread_id)
            .unwrap_or(None);
        line_rows.push(line_row(line, bots, answered, latest.as_deref()));
    }
    let mut ask_rows = Vec::new();
    let mut ask_ids = Vec::new();
    let approvals = compat.history.open_approvals().unwrap_or_default();
    for (thread, message) in approvals {
        let Some((bot_id, bot_name)) = bots.bot_of_thread.get(&thread) else {
            continue;
        };
        let Some(id) = message.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(card) = message.get("card") else {
            continue;
        };
        if card.get("requestId").and_then(Value::as_str).is_none() {
            continue;
        }
        let title = bots
            .title_of_thread
            .get(&thread)
            .cloned()
            .unwrap_or_else(|| bot_name.clone());
        let at = message.get("at").and_then(Value::as_u64).unwrap_or(0);
        let unread = !stored.seen_asks().contains(id);
        ask_rows.push(ask_row(
            &InboxAsk {
                id: id.to_owned(),
                thread: thread.clone(),
                bot_id: bot_id.clone(),
                bot_name: bot_name.clone(),
                title,
                group_id: bots.group_of_thread.get(&thread).cloned(),
                text: ask_text(card),
                at,
                card: card.clone(),
            },
            unread,
        ));
        ask_ids.push(id.to_owned());
    }
    Ok((inbox_view(line_rows, ask_rows), ask_ids))
}

async fn inbox_read_all(
    State(compat): State<Compat>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    device: Option<Extension<CompanionDevice>>,
    request: Request,
) -> Response {
    let _ = device;
    if request.method() != axum::http::Method::POST {
        return bad(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    if let Err(boxed) = peer(&compat, &headers, companion) {
        return *boxed;
    }
    match mutate_inbox(&compat, |stored, asks, bots| {
        stored.mark_all_read(|line| shown_line(line, bots));
        for id in asks {
            stored.mark_ask_read(id, true);
        }
        Ok(())
    }) {
        Ok(view) => Json(view).into_response(),
        Err(boxed) => *boxed,
    }
}

async fn inbox_line(
    State(compat): State<Compat>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    device: Option<Extension<CompanionDevice>>,
    request: Request,
) -> Response {
    let _ = device;
    if request.method() != axum::http::Method::POST {
        return bad(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    if let Err(boxed) = peer(&compat, &headers, companion) {
        return *boxed;
    }
    let mut segments = request.uri().path().rsplit('/');
    let action = segments.next().unwrap_or("");
    let id = segments.next().unwrap_or("");
    if !matches!(action, "read" | "unread" | "done") || !is_id(id) {
        return bad(StatusCode::NOT_FOUND, "no route");
    }
    if action == "done" {
        return match mutate_inbox(&compat, |stored, asks, bots| {
            if stored.mark_line_done(id, |line| shown_line(line, bots)) {
                return Ok(());
            }
            if asks.iter().any(|ask| ask == id) {
                return Err(err_key(
                    StatusCode::CONFLICT,
                    "serverError.inbox.answerRequired",
                    "This waits on your answer: answer it, or close it, where it asks.",
                ));
            }
            Err(err_key(
                StatusCode::NOT_FOUND,
                "serverError.inbox.lineMissing",
                "That line is not in your inbox.",
            ))
        }) {
            Ok(view) => Json(view).into_response(),
            Err(boxed) => *boxed,
        };
    }
    let read = action == "read";
    match mutate_inbox(&compat, |stored, asks, bots| {
        if stored.mark_line_read(id, read, |line| shown_line(line, bots)) {
            return Ok(());
        }
        if asks.iter().any(|ask| ask == id) {
            stored.mark_ask_read(id, read);
            return Ok(());
        }
        Err(err_key(
            StatusCode::NOT_FOUND,
            "serverError.inbox.lineMissing",
            "That line is not in your inbox.",
        ))
    }) {
        Ok(view) => Json(view).into_response(),
        Err(boxed) => *boxed,
    }
}

async fn read_json_body(request: Request, limit: usize) -> Fallible<Value> {
    let bytes = to_bytes(request.into_body(), limit.saturating_add(1))
        .await
        .map_err(|_| err(StatusCode::BAD_REQUEST, "invalid JSON body"))?;
    if bytes.len() > limit {
        return Err(err(StatusCode::PAYLOAD_TOO_LARGE, "body too large"));
    }
    if bytes.is_empty() {
        return Ok(Value::Object(Default::default()));
    }
    serde_json::from_slice(&bytes).map_err(|_| err(StatusCode::BAD_REQUEST, "invalid JSON body"))
}

fn write_json_file(dir: &std::path::Path, name: &str, value: &Value) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    let mut staged = tempfile::NamedTempFile::new_in(dir).map_err(io::Error::other)?;
    use std::io::Write;
    staged.write_all(&bytes).map_err(io::Error::other)?;
    staged.as_file().sync_all().map_err(io::Error::other)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(staged.path(), std::fs::Permissions::from_mode(0o600))
        .map_err(io::Error::other)?;
    staged
        .persist(dir.join(name))
        .map_err(|error| io::Error::other(error.error))?;
    std::fs::File::open(dir)
        .and_then(|dir| dir.sync_all())
        .map_err(io::Error::other)?;
    Ok(())
}

fn disk_config(data_dir: &std::path::Path) -> Value {
    std::fs::read(data_dir.join("config.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null)
}

fn disk_string(config: &Value, keys: &[&str]) -> String {
    let mut current = config;
    for key in keys {
        current = match current.get(*key) {
            Some(next) => next,
            None => return String::new(),
        };
    }
    current.as_str().unwrap_or("").to_owned()
}

fn key_configured(config: &Value, kind: &str) -> bool {
    let section = config.get(kind);
    let key = section
        .and_then(|section| section.get("key").or_else(|| section.get("apiKey")))
        .and_then(Value::as_str)
        .unwrap_or("");
    !key.trim().is_empty()
}

fn config_view(data_dir: &std::path::Path) -> Value {
    let config = disk_config(data_dir);
    let profile = config.get("profile");
    let mut providers = serde_json::Map::new();
    for kind in [
        "anthropic",
        "openai",
        "openrouter",
        "xai",
        "mistral",
        "cerebras",
        "groq",
        "greenference",
        "modelgo",
        "meta",
        "deepseek",
        "opencodeGo",
    ] {
        providers.insert(
            kind.to_owned(),
            json!({ "configured": key_configured(&config, kind) }),
        );
    }
    let openai_compat_url = disk_string(&config, &["openaiCompat", "url"]);
    json!({
        "profile": {
            "name": disk_string(&config, &["profile", "name"]),
            "email": disk_string(&config, &["profile", "email"]),
            "aboutMe": disk_string(&config, &["profile", "aboutMe"]),
        },
        "computerName": disk_string(&config, &["computerName"]),
        "language": disk_string(&config, &["language"]),
        "everyBotRules": disk_string(&config, &["everyBotRules"]),
        "edition": { "edition": "oss", "features": [] },
        "signIn": { "admins": [], "members": [] },
        "anthropic": providers["anthropic"],
        "openai": providers["openai"],
        "openrouter": providers["openrouter"],
        "openaiCompat": {
            "configured": key_configured(&config, "openaiCompat"),
            "url": openai_compat_url,
        },
        "xai": providers["xai"],
        "mistral": providers["mistral"],
        "cerebras": providers["cerebras"],
        "groq": providers["groq"],
        "greenference": providers["greenference"],
        "modelgo": providers["modelgo"],
        "meta": providers["meta"],
        "deepseek": providers["deepseek"],
        "opencodeGo": providers["opencodeGo"],
        "features": {},
        "live": {},
        "onboarding": {
            "completedAt": "",
            "version": 0,
            "hintsSeen": [],
        },
        "avatarUrl": profile.and_then(|profile| profile.get("avatarUrl")).cloned().unwrap_or(Value::Null),
    })
}

fn is_phone_profile_photo_patch(body: &Value) -> bool {
    let Some(object) = body.as_object() else {
        return false;
    };
    if object.len() != 1 {
        return false;
    }
    let Some(profile) = object.get("profile").and_then(Value::as_object) else {
        return false;
    };
    profile.len() == 1 && profile.get("avatarUrl").and_then(Value::as_str).is_some()
}

fn is_phone_provider_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if let Some(host) = lower
        .strip_prefix("https://")
        .and_then(|rest| rest.split('/').next())
    {
        return !host.is_empty();
    }
    if let Some(host) = lower
        .strip_prefix("http://")
        .and_then(|rest| rest.split('/').next())
    {
        let host = host.split(':').next().unwrap_or("");
        return matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]");
    }
    false
}

fn is_phone_key_patch(body: &Value) -> bool {
    const KINDS: &[(&str, &[(&str, bool)])] = &[
        ("anthropic", &[("key", true), ("everyClaudeBot", false)]),
        ("openai", &[("key", true)]),
        ("openrouter", &[("key", true)]),
        ("xai", &[("key", true)]),
        ("mistral", &[("key", true)]),
        ("cerebras", &[("key", true)]),
        ("groq", &[("key", true)]),
        ("greenference", &[("key", true)]),
        ("modelgo", &[("key", true)]),
        ("meta", &[("key", true)]),
        ("deepseek", &[("key", true)]),
        ("opencodeGo", &[("apiKey", true)]),
        (
            "openaiCompat",
            &[("key", true), ("url", true), ("model", true)],
        ),
    ];
    let Some(object) = body.as_object() else {
        return false;
    };
    if object.is_empty() {
        return false;
    }
    object.iter().all(|(kind, entry)| {
        let Some(fields) = KINDS
            .iter()
            .find(|(name, _)| name == kind)
            .map(|(_, fields)| fields)
        else {
            return false;
        };
        let key_field = if kind == "opencodeGo" {
            "apiKey"
        } else {
            "key"
        };
        let Some(entry) = entry.as_object() else {
            return false;
        };
        if entry.get(key_field).and_then(Value::as_str).is_none() {
            return false;
        }
        if !entry.iter().all(|(name, value)| {
            fields
                .iter()
                .find(|(field, _)| field == name)
                .is_some_and(|(_, is_string)| {
                    if *is_string {
                        value.is_string()
                    } else {
                        value.is_boolean()
                    }
                })
        }) {
            return false;
        }
        let (mut url, mut key) = (None, None);
        for (name, value) in entry {
            if *name == "url" {
                url = value.as_str();
            }
            if *name == "key" {
                key = value.as_str();
            }
        }
        url.is_none_or(|url| {
            key.is_some_and(|key| !key.trim().is_empty()) && is_phone_provider_url(url)
        })
    })
}

fn merge_patch(target: &mut Value, patch: &Value) {
    match (target, patch) {
        (Value::Object(target), Value::Object(patch)) => {
            for (key, value) in patch {
                match target.get_mut(key) {
                    Some(slot) => merge_patch(slot, value),
                    None => {
                        target.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        (slot, value) => *slot = value.clone(),
    }
}

async fn config(
    State(compat): State<Compat>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    device: Option<Extension<CompanionDevice>>,
    request: Request,
) -> Response {
    let method = request.method().clone();
    let reader = match peer(&compat, &headers, companion) {
        Ok(reader) => reader,
        Err(boxed) => return *boxed,
    };
    if method == axum::http::Method::GET {
        return Json(config_view(&compat.data_dir)).into_response();
    }
    if method != axum::http::Method::PUT && method != axum::http::Method::PATCH {
        return bad(
            StatusCode::NOT_FOUND,
            &format!("no route: {method} /api/config"),
        );
    }
    let body = match read_json_body(request, CONFIG_BODY_MAX).await {
        Ok(body) => body,
        Err(boxed) => return *boxed,
    };
    let _ = device;
    if matches!(reader, FixturePeer::Companion)
        && !is_phone_key_patch(&body)
        && !is_phone_profile_photo_patch(&body)
    {
        return bad(
            StatusCode::FORBIDDEN,
            "From a phone, only API keys and your profile photo can be changed. Change other settings on your computer.",
        );
    }
    let Some(patch) = body.as_object() else {
        return bad(StatusCode::BAD_REQUEST, "nothing to save");
    };
    if patch.is_empty() {
        return bad(StatusCode::BAD_REQUEST, "nothing to save");
    }
    let Ok(_lease) = compat.lease.try_lock() else {
        return bad(
            StatusCode::SERVICE_UNAVAILABLE,
            "workspace write in progress",
        );
    };
    let mut config = disk_config(&compat.data_dir);
    if !config.is_object() {
        config = Value::Object(Default::default());
    }
    merge_patch(&mut config, &body);
    if write_json_file(&compat.data_dir, "config.json", &config).is_err() {
        return bad(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The settings could not be saved",
        );
    }
    Json(config_view(&compat.data_dir)).into_response()
}

async fn instances(
    State(compat): State<Compat>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    device: Option<Extension<CompanionDevice>>,
    request: Request,
) -> Response {
    let _ = device;
    if request.method() != axum::http::Method::GET {
        return bad(
            StatusCode::NOT_FOUND,
            &format!("no route: {} /api/instances", request.method()),
        );
    }
    if let Err(boxed) = peer(&compat, &headers, companion) {
        return *boxed;
    }
    Json(json!({ "instances": [], "claudeSignIn": "in-app" })).into_response()
}

async fn instances_hidden(
    State(compat): State<Compat>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    device: Option<Extension<CompanionDevice>>,
    request: Request,
) -> Response {
    let _ = device;
    if request.method() != axum::http::Method::GET {
        return bad(
            StatusCode::NOT_FOUND,
            &format!("no route: {} /api/instances/hidden", request.method()),
        );
    }
    if let Err(boxed) = peer(&compat, &headers, companion) {
        return *boxed;
    }
    Json(json!({ "instances": [] })).into_response()
}

const SELF_ONLY: &str = "Only a paired phone can register for alerts, and only for itself.";

fn activity_summary(registration: &Value) -> Value {
    let headlines = registration.get("headlines").cloned().unwrap_or(json!({}));
    let needs_you = headlines
        .get("needsYou")
        .and_then(Value::as_str)
        .unwrap_or("");
    let working = headlines
        .get("working")
        .and_then(Value::as_str)
        .unwrap_or("");
    let ongoing = registration
        .get("ongoing")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let kinds = registration
        .get("kinds")
        .cloned()
        .unwrap_or(json!(["needsYou", "working"]));
    let activities = registration
        .get("activities")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("botId").cloned())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let can_start = registration
        .get("startToken")
        .and_then(Value::as_str)
        .is_some();
    json!({
        "scheme": registration.get("scheme").cloned().unwrap_or(Value::Null),
        "headlines": { "needsYou": needs_you, "working": working },
        "ongoing": ongoing,
        "kinds": kinds,
        "activities": activities,
        "canStart": can_start,
    })
}

fn push_answer(compat: &Compat, key: &str) -> Value {
    let stored = compat.push.lock().expect("push store lock");
    let activity = stored.get(key).map(activity_summary);
    json!({ "push": "no-account", "activity": activity })
}

fn no_control(value: &str) -> bool {
    !value
        .chars()
        .any(|char| char.is_control() || char == '\u{2028}' || char == '\u{2029}')
}

fn headline_valid(value: &Value) -> bool {
    let Some(text) = value.as_str() else {
        return false;
    };
    let chars = text.chars().count();
    (1..=120).contains(&chars) && text.contains("{name}") && no_control(text)
}

fn apns_token(value: &Value) -> bool {
    let Some(token) = value.as_str() else {
        return false;
    };
    let token = token.trim().to_lowercase();
    (64..=200).contains(&token.len()) && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn status_valid(value: &Value) -> bool {
    let Some(text) = value.as_str() else {
        return false;
    };
    if text.trim() != text {
        return false;
    }
    let chars = text.chars().count();
    (1..=80).contains(&chars) && no_control(text)
}

fn visual_valid(value: &Value) -> bool {
    let Some(visual) = value.as_object() else {
        return false;
    };
    if visual.len() != 3 {
        return false;
    }
    let hex = |value: Option<&Value>| {
        value.and_then(Value::as_str).is_some_and(|color| {
            color.len() == 7
                && color.as_bytes()[0] == b'#'
                && color[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    };
    if !hex(visual.get("color")) {
        return false;
    }
    let Some(gradient) = visual.get("gradient").and_then(Value::as_array) else {
        return false;
    };
    if gradient.is_empty() || gradient.len() > 4 || !gradient.iter().all(|color| hex(Some(color))) {
        return false;
    }
    visual
        .get("body")
        .and_then(Value::as_str)
        .is_some_and(|body| {
            let mut chars = body.chars();
            matches!(chars.next(), Some('a'..='z'))
                && body.len() <= 40
                && body
                    .bytes()
                    .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
        })
}

fn activity_valid(body: &Value) -> bool {
    let Some(object) = body.as_object() else {
        return false;
    };
    if !object.keys().all(|key| {
        matches!(
            key.as_str(),
            "scheme"
                | "headlines"
                | "startToken"
                | "activities"
                | "visuals"
                | "fallbackVisual"
                | "ongoing"
                | "kinds"
                | "statuses"
        )
    }) {
        return false;
    }
    if !object
        .get("scheme")
        .and_then(Value::as_str)
        .is_some_and(|scheme| {
            matches!(
                scheme,
                "openmausbot" | "openmausbot-dev" | "openmausbot-next"
            )
        })
    {
        return false;
    }
    let Some(headlines) = object.get("headlines").and_then(Value::as_object) else {
        return false;
    };
    if headlines.len() != 2
        || !headline_valid(headlines.get("needsYou").unwrap_or(&Value::Null))
        || !headline_valid(headlines.get("working").unwrap_or(&Value::Null))
    {
        return false;
    }
    if let Some(token) = object.get("startToken")
        && !apns_token(token)
    {
        return false;
    }
    if let Some(activities) = object.get("activities") {
        let Some(items) = activities.as_array() else {
            return false;
        };
        if items.len() > 10
            || !items.iter().all(|item| {
                item.as_object().is_some_and(|item| {
                    item.len() == 2
                        && item
                            .get("botId")
                            .and_then(Value::as_str)
                            .is_some_and(push_id)
                        && apns_token(item.get("token").unwrap_or(&Value::Null))
                })
            })
        {
            return false;
        }
    }
    if let Some(visuals) = object.get("visuals") {
        let Some(visuals) = visuals.as_object() else {
            return false;
        };
        if visuals.len() > 60
            || !visuals
                .iter()
                .all(|(id, visual)| push_id(id) && visual_valid(visual))
        {
            return false;
        }
    }
    if let Some(fallback) = object.get("fallbackVisual")
        && !visual_valid(fallback)
    {
        return false;
    }
    if let Some(ongoing) = object.get("ongoing")
        && !ongoing.is_boolean()
    {
        return false;
    }
    if let Some(kinds) = object.get("kinds") {
        let Some(kinds) = kinds.as_array() else {
            return false;
        };
        if kinds.len() > 2
            || !kinds.iter().all(|kind| {
                kind.as_str()
                    .is_some_and(|kind| matches!(kind, "needsYou" | "working"))
            })
        {
            return false;
        }
    }
    if let Some(statuses) = object.get("statuses") {
        let Some(statuses) = statuses.as_object() else {
            return false;
        };
        if statuses.len() != 2 || !status_valid(statuses.get("working").unwrap_or(&Value::Null)) {
            return false;
        }
        let Some(needs) = statuses.get("needsYou").and_then(Value::as_object) else {
            return false;
        };
        if needs.len() != 4
            || ["approval", "question", "signIn", "other"]
                .iter()
                .any(|key| !status_valid(needs.get(*key).unwrap_or(&Value::Null)))
        {
            return false;
        }
    }
    true
}

fn push_response(body: Value) -> Response {
    let mut response = Json(body).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

async fn push_activity(
    State(compat): State<Compat>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    device: Option<Extension<CompanionDevice>>,
    request: Request,
) -> Response {
    let method = request.method().clone();
    let reader = match peer(&compat, &headers, companion) {
        Ok(reader) => reader,
        Err(boxed) => return *boxed,
    };
    let Some(key) = push_key(&compat.app.desktop, reader, &headers, device) else {
        return bad(StatusCode::FORBIDDEN, SELF_ONLY);
    };
    if method == axum::http::Method::GET {
        return push_response(push_answer(&compat, &key));
    }
    if method == axum::http::Method::DELETE {
        compat.push.lock().expect("push store lock").remove(&key);
        return push_response(push_answer(&compat, &key));
    }
    if method != axum::http::Method::PUT {
        return bad(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed");
    }
    if !headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|content| {
            content
                .split(';')
                .next()
                .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
        })
    {
        return bad(StatusCode::UNSUPPORTED_MEDIA_TYPE, "JSON required");
    }
    let body = match read_json_body(request, PUSH_BODY_MAX).await {
        Ok(body) => body,
        Err(boxed) => return *boxed,
    };
    if !body.is_object() || !activity_valid(&body) {
        return bad(StatusCode::BAD_REQUEST, "Invalid activity registration");
    }
    compat
        .push
        .lock()
        .expect("push store lock")
        .insert(key.clone(), body);
    push_response(push_answer(&compat, &key))
}

fn text_field(value: Option<&Value>, max: usize) -> Option<&str> {
    value?
        .as_str()
        .filter(|text| !text.trim().is_empty() && text.chars().count() <= max)
}

fn exact_id(value: Option<&Value>) -> Option<String> {
    let id = value?.as_str()?;
    (!id.is_empty() && id.len() <= 128 && id.trim() == id).then(|| id.to_owned())
}

fn limit_report() -> Value {
    let now = super::now_ms().unwrap_or(0);
    json!({ "checkedAt": now, "engines": [] })
}

async fn limit_resets(
    State(compat): State<Compat>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    device: Option<Extension<CompanionDevice>>,
    request: Request,
) -> Response {
    let _ = device;
    if request.method() != axum::http::Method::GET {
        return bad(
            StatusCode::NOT_FOUND,
            &format!("no route: {} /api/limit-resets", request.method()),
        );
    }
    if let Err(boxed) = peer(&compat, &headers, companion) {
        return *boxed;
    }
    let mut response = Json(limit_report()).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

async fn limit_continue(
    State(compat): State<Compat>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    device: Option<Extension<CompanionDevice>>,
    request: Request,
) -> Response {
    let _ = device;
    if request.method() != axum::http::Method::POST {
        return bad(
            StatusCode::NOT_FOUND,
            &format!("no route: {} /api/limit-resets/continue", request.method()),
        );
    }
    if let Err(boxed) = peer(&compat, &headers, companion) {
        return *boxed;
    }
    let body = match read_json_body(request, COMPAT_READ_MAX).await {
        Ok(body) => body,
        Err(boxed) => return *boxed,
    };
    let bot_id = exact_id(body.get("botId"));
    let thread_id = exact_id(body.get("threadId"));
    let (Some(bot_id), Some(thread_id)) = (bot_id, thread_id) else {
        return bad(StatusCode::BAD_REQUEST, "botId and threadId are required");
    };
    let snapshot = {
        let state = compat.app.workspace.state.lock().expect("workspace lock");
        (*state.snapshot).clone()
    };
    let bots = inbox_bots(&snapshot);
    if bots.bot_of_thread.get(&thread_id).map(|(id, _)| id) != Some(&bot_id) {
        return bad(StatusCode::NOT_FOUND, "no such conversation");
    }
    bad(
        StatusCode::CONFLICT,
        "This conversation has no engine to wait for.",
    )
}

async fn limit_after_reset(
    State(compat): State<Compat>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    device: Option<Extension<CompanionDevice>>,
    request: Request,
) -> Response {
    let _ = device;
    if request.method() != axum::http::Method::POST {
        return bad(
            StatusCode::NOT_FOUND,
            &format!(
                "no route: {} /api/limit-resets/after-reset",
                request.method()
            ),
        );
    }
    if let Err(boxed) = peer(&compat, &headers, companion) {
        return *boxed;
    }
    let body = match read_json_body(request, COMPAT_READ_MAX).await {
        Ok(body) => body,
        Err(boxed) => return *boxed,
    };
    if text_field(body.get("routineId"), 200).is_none()
        || text_field(body.get("engine"), 128).is_none()
    {
        return bad(StatusCode::BAD_REQUEST, "routineId and engine are required");
    }
    bad(
        StatusCode::CONFLICT,
        "That limit's reset time is not known yet.",
    )
}

async fn limit_release(
    State(compat): State<Compat>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    device: Option<Extension<CompanionDevice>>,
    request: Request,
) -> Response {
    let _ = device;
    if request.method() != axum::http::Method::POST {
        return bad(
            StatusCode::NOT_FOUND,
            &format!("no route: {} /api/limit-resets/release", request.method()),
        );
    }
    if let Err(boxed) = peer(&compat, &headers, companion) {
        return *boxed;
    }
    let body = match read_json_body(request, COMPAT_READ_MAX).await {
        Ok(body) => body,
        Err(boxed) => return *boxed,
    };
    if exact_id(body.get("engine")).is_none() {
        return bad(StatusCode::BAD_REQUEST, "engine is required");
    }
    Json(limit_report()).into_response()
}

async fn live_call(
    State(compat): State<Compat>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    device: Option<Extension<CompanionDevice>>,
    request: Request,
) -> Response {
    let _ = device;
    if request.method() != axum::http::Method::GET {
        return bad(
            StatusCode::NOT_FOUND,
            &format!("no route: {} /api/live/call", request.method()),
        );
    }
    if let Err(boxed) = peer(&compat, &headers, companion) {
        return *boxed;
    }
    Json(json!({ "call": null })).into_response()
}

async fn live_call_end(
    State(compat): State<Compat>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    device: Option<Extension<CompanionDevice>>,
    request: Request,
) -> Response {
    let _ = device;
    if request.method() != axum::http::Method::POST {
        return bad(
            StatusCode::NOT_FOUND,
            &format!("no route: {} /api/live/call/end", request.method()),
        );
    }
    if let Err(boxed) = peer(&compat, &headers, companion) {
        return *boxed;
    }
    let body = match read_json_body(request, COMPAT_READ_MAX).await {
        Ok(body) => body,
        Err(boxed) => return *boxed,
    };
    let valid = body.as_object().is_some_and(|object| {
        object.len() == 1
            && object
                .get("callId")
                .and_then(Value::as_str)
                .is_some_and(|id| !id.is_empty() && id.len() <= 120)
    });
    if !valid {
        return bad(StatusCode::BAD_REQUEST, "The request was not valid.");
    }
    bad(StatusCode::NOT_FOUND, "That call is not running.")
}

async fn live_session(
    State(compat): State<Compat>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    device: Option<Extension<CompanionDevice>>,
    request: Request,
) -> Response {
    let _ = device;
    if request.method() != axum::http::Method::POST {
        return bad(
            StatusCode::NOT_FOUND,
            &format!("no route: {} /api/live/session", request.method()),
        );
    }
    if let Err(boxed) = peer(&compat, &headers, companion) {
        return *boxed;
    }
    let body = match read_json_body(request, COMPAT_READ_MAX).await {
        Ok(body) => body,
        Err(boxed) => return *boxed,
    };
    if !session_valid(&body) {
        return bad(StatusCode::BAD_REQUEST, "The call request was not valid.");
    }
    let snapshot = {
        let state = compat.app.workspace.state.lock().expect("workspace lock");
        (*state.snapshot).clone()
    };
    let bots = inbox_bots(&snapshot);
    let bot_id = body.get("botId").and_then(Value::as_str).unwrap_or("");
    let known_bot = snapshot
        .get("bots")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items
                .iter()
                .any(|bot| bot.get("id").and_then(Value::as_str) == Some(bot_id))
        });
    if !known_bot {
        return bad(StatusCode::NOT_FOUND, "That bot or chat does not exist.");
    }
    if let Some(thread) = body.get("threadId").and_then(Value::as_str)
        && bots.bot_of_thread.get(thread).map(|(id, _)| id) != Some(&bot_id.to_owned())
    {
        return bad(StatusCode::NOT_FOUND, "That bot or chat does not exist.");
    }
    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": "Live calls use your own OpenAI key. Add it in Settings → AI → Other services.",
            "needsKey": true,
        })),
    )
        .into_response()
}

fn session_valid(body: &Value) -> bool {
    let Some(object) = body.as_object() else {
        return false;
    };
    let mut checked = 0;
    for (key, value) in object {
        match key.as_str() {
            "botId" | "threadId" => {
                if !value.as_str().is_some_and(|id| {
                    !id.is_empty()
                        && id.len() <= 120
                        && id
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
                }) {
                    return false;
                }
            }
            "sdp" => {
                if !value
                    .as_str()
                    .is_some_and(|sdp| !sdp.is_empty() && sdp.len() <= 64 * 1024)
                {
                    return false;
                }
            }
            "client" => {
                if !value
                    .as_str()
                    .is_some_and(|client| matches!(client, "desktop" | "web" | "ios" | "android"))
                {
                    return false;
                }
            }
            "relays" => {
                if !value.as_array().is_some_and(|relays| {
                    !relays.is_empty()
                        && relays.len() <= 4
                        && relays.iter().all(|relay| relay.as_str() == Some("gemini"))
                }) {
                    return false;
                }
            }
            "verbatim" => {
                if value != &Value::Bool(true) {
                    return false;
                }
            }
            _ => return false,
        }
        checked += 1;
    }
    let has_bot = object.contains_key("botId");
    let has_client = object.contains_key("client");
    checked >= 2 && has_bot && has_client
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::Desktop;
    use axum::body::Body;
    use std::collections::BTreeMap;
    use tower::ServiceExt;

    fn test_compat(files: &[(&str, &str)]) -> (Compat, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("fixture dir");
        for (name, bytes) in files {
            std::fs::write(dir.path().join(name), bytes).expect("fixture file");
        }
        let lease = WorkspaceLease::acquire(dir.path()).expect("fixture lease");
        let history = Arc::new(History::open(&lease).expect("fixture history"));
        let lease = Arc::new(LeaseMutex::new(lease));
        let desktop = Arc::new(Desktop::for_fixture_test([b'k'; 43]));
        let (_running, stopping) = tokio::sync::watch::channel(());
        let snapshot = serde_json::Map::from_iter([
            (
                "bots".to_owned(),
                json!([{
                    "id": "bot-1",
                    "name": "Fixture Starter",
                    "threadId": "thread-1",
                    "mainThreadId": "thread-1",
                    "tasks": [{ "threadId": "thread-1", "title": "Persisted request" }],
                }]),
            ),
            ("groups".to_owned(), json!([])),
        ]);
        let app = FixtureRouter {
            desktop,
            workspace: Arc::new(super::super::Workspace::from_fixture(
                super::super::Fixture {
                    epoch: "compat".to_owned(),
                    snapshot,
                },
            )),
            stopping,
            snapshot_history: None,
        };
        (
            Compat::new(app, dir.path().to_path_buf(), lease, history),
            dir,
        )
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::HOST,
            header::HeaderValue::from_static("127.0.0.1:1"),
        );
        for (name, value) in pairs {
            headers.insert(
                name.parse::<header::HeaderName>().expect("header name"),
                value.parse::<header::HeaderValue>().expect("header value"),
            );
        }
        headers
    }

    async fn call(
        compat: &Compat,
        method: &str,
        path: &str,
        headers: HeaderMap,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let app = router(compat.clone());
        let request = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .body(Body::from(
                body.map(|body| body.to_string()).unwrap_or_default(),
            ))
            .expect("request");
        let (mut parts, body) = request.into_parts();
        parts.headers = headers;
        let response = app
            .oneshot(axum::http::Request::from_parts(parts, body))
            .await
            .expect("router response");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("response body");
        let json: Value = serde_json::from_slice(&bytes)
            .unwrap_or(Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        (status, json)
    }

    #[test]
    fn clip_matches_the_pinned_truncation() {
        assert_eq!(clip_text("  padded  ", 10), "padded");
        assert_eq!(clip_text("short", 10), "short");
        assert_eq!(clip_text("abcdefghij", 10), "abcdefghij");
        assert_eq!(clip_text("abcdefghijk", 10), "abcdefghi…");
        assert_eq!(clip_text("a👍b👍c", 4), "a👍…");
    }

    #[test]
    fn phone_patches_match_the_pinned_key_rules() {
        assert!(is_phone_key_patch(
            &json!({ "openai": { "key": "sk-test" } })
        ));
        assert!(is_phone_key_patch(
            &json!({ "openaiCompat": { "key": "k", "url": "https://llm.example.test/v1", "model": "m" } })
        ));
        assert!(is_phone_key_patch(
            &json!({ "openaiCompat": { "key": "k", "url": "http://127.0.0.1:11434" } })
        ));
        assert!(is_phone_profile_photo_patch(
            &json!({ "profile": { "avatarUrl": "https://cdn.example.test/a.png" } })
        ));
        for invalid in [
            json!({}),
            json!({ "openai": { "key": 1 } }),
            json!({ "openai": {} }),
            json!({ "unknown": { "key": "k" } }),
            json!({ "anthropic": { "key": "k", "everyClaudeBot": "yes" } }),
            json!({ "openaiCompat": { "key": "", "url": "http://relay.example.test" } }),
            json!({ "openaiCompat": { "key": "k", "url": "http://relay.example.test" } }),
            json!({ "profile": { "avatarUrl": "x", "name": "y" } }),
            json!({ "profile": { "name": "y" } }),
            json!({ "openai": { "key": "k" }, "unknown": 1 }),
            json!("nope"),
        ] {
            let photo = is_phone_profile_photo_patch(&invalid);
            let keys = is_phone_key_patch(&invalid);
            assert!(!photo && !keys, "must refuse {invalid}");
        }
        assert!(!is_phone_key_patch(
            &json!({ "openai": { "key": "k" }, "profile": { "avatarUrl": "x" } })
        ));
    }

    #[test]
    fn activity_registrations_match_the_pinned_schema() {
        let valid = json!({
            "scheme": "openmausbot",
            "headlines": { "needsYou": "{name} needs you", "working": "{name} is working" },
        });
        assert!(activity_valid(&valid));
        let full = json!({
            "scheme": "openmausbot-dev",
            "headlines": { "needsYou": "{name} needs you", "working": "{name} is working" },
            "startToken": "ab".repeat(32),
            "activities": [{ "botId": "bot-1", "token": "cd".repeat(32) }],
            "ongoing": true,
            "kinds": ["needsYou"],
            "statuses": {
                "working": "Working",
                "needsYou": { "approval": "A", "question": "Q", "signIn": "S", "other": "O" },
            },
        });
        assert!(activity_valid(&full));
        for invalid in [
            json!({}),
            json!({ "scheme": "openmausbot" }),
            json!({ "scheme": "other", "headlines": { "needsYou": "{name} x", "working": "{name} y" } }),
            json!({ "scheme": "openmausbot", "headlines": { "needsYou": "no placeholder", "working": "{name} y" } }),
            json!({ "scheme": "openmausbot", "headlines": { "needsYou": "{name} x", "working": "{name} y" }, "extra": 1 }),
            json!({ "scheme": "openmausbot", "headlines": { "needsYou": "{name} x", "working": "{name} y" }, "ongoing": "yes" }),
            json!({ "scheme": "openmausbot", "headlines": { "needsYou": "{name} x", "working": "{name} y" }, "kinds": ["other"] }),
            json!({ "scheme": "openmausbot", "headlines": { "needsYou": "{name} x", "working": "{name} y" }, "activities": [{ "botId": "b" }] }),
            json!({ "scheme": "openmausbot", "headlines": { "needsYou": "{name} x", "working": "{name} y" }, "startToken": "short" }),
        ] {
            assert!(!activity_valid(&invalid), "must refuse {invalid}");
        }
        let summary = activity_summary(&full);
        assert_eq!(
            summary,
            json!({
                "scheme": "openmausbot-dev",
                "headlines": { "needsYou": "{name} needs you", "working": "{name} is working" },
                "ongoing": true,
                "kinds": ["needsYou"],
                "activities": ["bot-1"],
                "canStart": true,
            })
        );
    }

    #[test]
    fn live_session_bodies_match_the_pinned_shape() {
        assert!(session_valid(
            &json!({ "botId": "bot-1", "client": "android" })
        ));
        assert!(session_valid(
            &json!({ "botId": "bot-1", "threadId": "thread-1", "sdp": "v=0", "client": "ios", "relays": ["gemini"], "verbatim": true })
        ));
        for invalid in [
            json!({ "botId": "bot-1" }),
            json!({ "client": "ios" }),
            json!({ "botId": "../x", "client": "ios" }),
            json!({ "botId": "bot-1", "client": "fridge" }),
            json!({ "botId": "bot-1", "client": "ios", "relays": ["fish"] }),
            json!({ "botId": "bot-1", "client": "ios", "verbatim": false }),
            json!({ "botId": "bot-1", "client": "ios", "extra": 1 }),
        ] {
            assert!(!session_valid(&invalid), "must refuse {invalid}");
        }
        assert!(exact_id(Some(&json!("thread-1"))).is_some());
        assert!(exact_id(Some(&json!(" padded "))).is_none());
        assert!(exact_id(Some(&json!(""))).is_none());
    }

    #[test]
    fn inbox_counts_cover_only_waiting_and_unread_news() {
        assert!(counts_for_view(
            &json!({ "kind": "ask", "tab": "needs-you", "unread": false })
        ));
        assert!(counts_for_view(
            &json!({ "kind": "message", "tab": "info", "unread": true })
        ));
        assert!(!counts_for_view(
            &json!({ "kind": "message", "tab": "info", "unread": false })
        ));
        assert!(!counts_for_view(
            &json!({ "kind": "result", "tab": "info", "unread": true })
        ));
        assert!(!counts_for_view(
            &json!({ "kind": "message", "tab": "done", "unread": true })
        ));
    }

    #[test]
    fn push_keys_come_only_from_a_paired_device() {
        let desktop = Desktop::for_fixture_test([b'k'; 43]);
        let forged = headers(&[("x-openmausbot-companion-device", "phone-1")]);
        assert_eq!(push_key(&desktop, FixturePeer::Local, &forged, None), None);
        assert_eq!(
            push_key(&desktop, FixturePeer::Companion, &forged, None),
            None
        );
        assert_eq!(
            push_key(&desktop, FixturePeer::Companion, &headers(&[]), None),
            None
        );
        assert_eq!(
            push_key(
                &desktop,
                FixturePeer::Companion,
                &forged,
                Some(Extension(CompanionDevice("authenticated-phone".to_owned()))),
            ),
            Some("companion:authenticated-phone".to_owned())
        );
    }

    #[tokio::test]
    async fn config_changes_respect_the_workspace_lease_and_keep_prior_settings() {
        let (compat, dir) = test_compat(&[("config.json", "{\"language\":\"en\"}")]);
        let held = compat.lease.lock().await;
        let owner = headers(&[("x-openmausbot-desktop-owner", &"k".repeat(43))]);
        let patch = json!({ "computerName": "Fixture computer" });
        assert_eq!(
            call(
                &compat,
                "PATCH",
                "/api/config",
                owner.clone(),
                Some(patch.clone())
            )
            .await
            .0,
            StatusCode::SERVICE_UNAVAILABLE,
        );
        assert_eq!(disk_config(dir.path()), json!({ "language": "en" }));
        write_json_file(
            dir.path(),
            "config.json",
            &json!({ "language": "vi", "profile": { "name": "Owner" } }),
        )
        .unwrap();
        drop(held);
        assert_eq!(
            call(&compat, "PATCH", "/api/config", owner, Some(patch))
                .await
                .0,
            StatusCode::OK
        );
        assert_eq!(
            disk_config(dir.path()),
            json!({
                "language": "vi", "profile": { "name": "Owner" }, "computerName": "Fixture computer",
            })
        );
    }

    #[tokio::test]
    async fn missing_routes_answer_like_the_pinned_harness() {
        let (compat, _dir) = test_compat(&[]);
        let plain = headers(&[]);
        let (status, body) = call(&compat, "GET", "/api/live/call", plain.clone(), None).await;
        assert_eq!((status, body), (StatusCode::OK, json!({ "call": null })));
        let (status, _) = call(&compat, "GET", "/api/inbox", plain.clone(), None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = call(&compat, "GET", "/api/inbox/count", plain.clone(), None).await;
        assert_eq!((status, body), (StatusCode::OK, json!({ "count": 0 })));
        let (status, body) = call(&compat, "GET", "/api/instances", plain.clone(), None).await;
        assert_eq!(
            (status, body),
            (
                StatusCode::OK,
                json!({ "instances": [], "claudeSignIn": "in-app" })
            )
        );
        let (status, _) = call(&compat, "GET", "/api/config", plain.clone(), None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = call(&compat, "GET", "/api/limit-resets", plain, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.get("engines"), Some(&json!([])));
    }

    #[tokio::test]
    async fn unauthenticated_and_foreign_requests_are_refused() {
        let (compat, _dir) = test_compat(&[]);
        for extra in [
            vec![("x-forwarded-for", "203.0.113.9")],
            vec![("authorization", "Bearer omb_sess_unknown")],
            vec![("origin", "https://fixture.invalid")],
        ] {
            let (status, _) = call(&compat, "GET", "/api/inbox", headers(&extra), None).await;
            assert!(
                status == StatusCode::FORBIDDEN || status == StatusCode::UNAUTHORIZED,
                "{extra:?} must be refused"
            );
            let (status, _) = call(&compat, "GET", "/api/config", headers(&extra), None).await;
            assert!(
                status == StatusCode::FORBIDDEN || status == StatusCode::UNAUTHORIZED,
                "{extra:?} must be refused"
            );
        }
        let (compat, _dir) = test_compat(&[]);
        let (status, body) = call(&compat, "GET", "/api/push/activity", headers(&[]), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body.get("error"), Some(&json!(SELF_ONLY)));
        let (status, _) = call(&compat, "POST", "/api/inbox", headers(&[]), None).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn inbox_marks_follow_the_pinned_acknowledgements() {
        let line = json!({ "version": 1, "lines": [{
            "id": "news-1", "botId": "bot-1", "threadId": "thread-1", "kind": "message",
            "from": "Fixture Starter", "text": "The report is ready.", "at": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64,
        }], "seenAsks": [] }).to_string();
        let (compat, _dir) = test_compat(&[("place-inbox.json", &line)]);
        let plain = headers(&[("x-openmausbot-desktop-owner", &"k".repeat(43))]);
        let (_, view) = call(&compat, "GET", "/api/inbox", plain.clone(), None).await;
        assert_eq!(view.get("botId"), Some(&Value::Null));
        let rows = view
            .get("rows")
            .and_then(Value::as_array)
            .expect("inbox rows");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get("kind"), Some(&json!("message")));
        assert_eq!(rows[0].get("tab"), Some(&json!("info")));
        assert_eq!(rows[0].get("replies"), Some(&json!(true)));
        assert_eq!(
            rows[0].get("origin"),
            Some(&json!({
                "botId": "bot-1", "threadId": "thread-1", "title": "Persisted request", "messageId": "news-1",
            }))
        );
        let (_, count) = call(&compat, "GET", "/api/inbox/count", plain.clone(), None).await;
        assert_eq!(count, json!({ "count": 1 }));
        let (status, _) = call(
            &compat,
            "POST",
            "/api/inbox/guest-1/read",
            plain.clone(),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (_, marked) = call(
            &compat,
            "POST",
            "/api/inbox/news-1/read",
            plain.clone(),
            None,
        )
        .await;
        assert_eq!(marked["rows"][0]["unread"], json!(false));
        let (_, count) = call(&compat, "GET", "/api/inbox/count", plain.clone(), None).await;
        assert_eq!(count, json!({ "count": 0 }));
        let (_, done) = call(
            &compat,
            "POST",
            "/api/inbox/news-1/done",
            plain.clone(),
            None,
        )
        .await;
        assert_eq!(done["rows"][0]["tab"], json!("done"));
        let (_, all) = call(&compat, "POST", "/api/inbox/read-all", plain.clone(), None).await;
        assert_eq!(all["rows"][0]["unread"], json!(false));
    }

    #[tokio::test]
    async fn config_round_trips_through_the_fixture_file() {
        let (compat, _dir) = test_compat(&[]);
        let plain = headers(&[("x-openmausbot-desktop-owner", &"k".repeat(43))]);
        let (_, before) = call(&compat, "GET", "/api/config", plain.clone(), None).await;
        assert_eq!(
            before.get("edition"),
            Some(&json!({ "edition": "oss", "features": [] }))
        );
        assert_eq!(before.get("openai"), Some(&json!({ "configured": false })));
        let (status, _) = call(
            &compat,
            "PUT",
            "/api/config",
            plain.clone(),
            Some(json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, after) = call(
            &compat,
            "PUT",
            "/api/config",
            plain.clone(),
            Some(json!({ "openai": { "key": "sk-test" }, "computerName": "Fixture Mac" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(after.get("computerName"), Some(&json!("Fixture Mac")));
        assert_eq!(after.get("openai"), Some(&json!({ "configured": true })));
        let disk: BTreeMap<String, Value> = serde_json::from_slice(
            &std::fs::read(_dir.path().join("config.json")).expect("saved config"),
        )
        .expect("config json");
        assert_eq!(disk.get("computerName"), Some(&json!("Fixture Mac")));
    }

    #[tokio::test]
    async fn limit_and_live_refusals_match_the_pinned_wire() {
        let (compat, _dir) = test_compat(&[]);
        let plain = headers(&[("x-openmausbot-desktop-owner", &"k".repeat(43))]);
        let (status, _) = call(
            &compat,
            "POST",
            "/api/limit-resets/continue",
            plain.clone(),
            Some(json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, body) = call(
            &compat,
            "POST",
            "/api/limit-resets/continue",
            plain.clone(),
            Some(json!({ "botId": "bot-1", "threadId": "missing" })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body.get("error"), Some(&json!("no such conversation")));
        let (status, body) = call(
            &compat,
            "POST",
            "/api/limit-resets/continue",
            plain.clone(),
            Some(json!({ "botId": "bot-1", "threadId": "thread-1" })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            body.get("error"),
            Some(&json!("This conversation has no engine to wait for."))
        );
        let (status, _) = call(
            &compat,
            "POST",
            "/api/limit-resets/after-reset",
            plain.clone(),
            Some(json!({ "routineId": "r-1", "engine": "openai" })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = call(
            &compat,
            "POST",
            "/api/limit-resets/release",
            plain.clone(),
            Some(json!({ "engine": "openai" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = call(
            &compat,
            "POST",
            "/api/live/call/end",
            plain.clone(),
            Some(json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            body.get("error"),
            Some(&json!("The request was not valid."))
        );
        let (status, body) = call(
            &compat,
            "POST",
            "/api/live/call/end",
            plain.clone(),
            Some(json!({ "callId": "call-1" })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body.get("error"), Some(&json!("That call is not running.")));
        let (status, _) = call(
            &compat,
            "POST",
            "/api/live/session",
            plain.clone(),
            Some(json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, body) = call(
            &compat,
            "POST",
            "/api/live/session",
            plain.clone(),
            Some(json!({ "botId": "missing", "client": "android" })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            body.get("error"),
            Some(&json!("That bot or chat does not exist."))
        );
        let (status, body) = call(
            &compat,
            "POST",
            "/api/live/session",
            plain,
            Some(json!({ "botId": "bot-1", "client": "android" })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body.get("needsKey"), Some(&json!(true)));
    }

    #[tokio::test]
    async fn ask_rows_keep_their_card_until_answered_where_asked() {
        let (compat, _dir) = test_compat(&[]);
        let stored = DurableInbox::empty();
        let card = json!({
            "title": "Approval needed",
            "subtitle": "echo fixture-approval",
            "options": ["Allow", "Deny"],
            "requestId": "fixture-tool-ask-1",
            "requestType": "permission",
            "tool": "Bash",
        });
        let mut asks = vec![ask_row(
            &InboxAsk {
                id: "ask-1".to_owned(),
                thread: "thread-1".to_owned(),
                bot_id: "bot-1".to_owned(),
                bot_name: "Fixture Starter".to_owned(),
                title: "Persisted request".to_owned(),
                group_id: None,
                text: ask_text(&card),
                at: 1_765_000_000_001,
                card: card.clone(),
            },
            !stored.seen_asks().contains("ask-1"),
        )];
        assert_eq!(asks[0]["tab"], json!("needs-you"));
        assert_eq!(asks[0]["card"], card);
        let view = inbox_view(Vec::new(), asks.clone());
        assert_eq!(view["rows"][0]["id"], json!("ask-1"));
        assert_eq!(view["botId"], Value::Null);
        let plain = headers(&[("x-openmausbot-desktop-owner", &"k".repeat(43))]);
        let (status, body) = call(
            &compat,
            "POST",
            "/api/inbox/ask-1/done",
            plain.clone(),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            body.get("errorKey"),
            Some(&json!("serverError.inbox.lineMissing"))
        );
        asks.clear();
        let _ = asks;
    }
}
