//! A room's conversations: new ones, the one that is open, their settings and what has been read (pinned Node's room parts of
//! `routes/channels.ts`).

use super::{answer, body_json, js_length, now_ms, refuse, set, word};
use crate::workspace::turn_text::parse_send_id;
use crate::workspace::writable::{
    ConversationWrites, Gate as Lease, publish_read_notifications, settings,
};
use crate::workspace::{
    DEFAULT_PAGE, MESSAGE_PAGE_MAX,
    history::{Anchor, ReadPosition},
    message_limit, projection,
    snapshot_cache::limit_messages,
};
use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{FromRequest, Path, RawQuery, Request, State};
use axum::http::{Extensions, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use omb_backend::js_data::trim;
use omb_backend::registry::{
    DesktopSendId, RoomTaskSave, create_room_task, patch_room, patch_room_task, select_room_task,
};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};
use std::io;

fn error(status: StatusCode, message: &'static str) -> Response {
    refuse(status, message)
}

/// The paired phone a call comes from, which its send ids belong to.
fn device(extensions: &Extensions, headers: &HeaderMap) -> Option<String> {
    #[cfg(feature = "companion-direct")]
    if let Some(task) =
        extensions.get::<omb_backend::companion::direct::origin::CompanionRoomTask>()
    {
        return Some(task.device().to_owned());
    }
    #[cfg(not(feature = "companion-direct"))]
    let _ = extensions;
    // Without the companion's own proof the two headers mean nothing, and the gate took the call as the desktop's.
    headers
        .get("x-openmausbot-companion-auth")
        .and_then(|_| headers.get("x-openmausbot-companion-device"))
        .and_then(|device| device.to_str().ok())
        .map(str::to_owned)
}

pub(super) async fn create(
    State(writes): State<ConversationWrites>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    if request.method() != Method::POST {
        return no_route(request.method(), &format!("/api/groups/{id}/tasks"));
    }
    let device = device(request.extensions(), request.headers());
    let data = match Bytes::from_request(request, &()).await {
        Ok(data) => data,
        Err(rejection) if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return error(StatusCode::PAYLOAD_TOO_LARGE, "body too large");
        }
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON body"),
    };
    let body = if data.is_empty() {
        Value::Object(Default::default())
    } else {
        let Ok(body) = serde_json::from_str(&String::from_utf8_lossy(&data)) else {
            return error(StatusCode::BAD_REQUEST, "invalid JSON body");
        };
        body
    };
    let Value::Object(mut body) = body else {
        return error(StatusCode::BAD_REQUEST, "body must be a JSON object");
    };
    let title = match body.remove("title") {
        None => String::new(),
        Some(Value::String(title)) => title,
        Some(_) => return error(StatusCode::BAD_REQUEST, "title must be text"),
    };
    let activate = match body.remove("activate") {
        None => true,
        Some(Value::Bool(activate)) => activate,
        Some(_) => return error(StatusCode::BAD_REQUEST, "title must be text"),
    };
    let Ok(send_id) = parse_send_id(body.remove("sendId")) else {
        return error(
            StatusCode::BAD_REQUEST,
            "sendId must be a client-generated id",
        );
    };
    let Some(slot) = writes.slot() else {
        return busy();
    };
    let lease = writes.writable.lease.clone().lock_owned().await;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        persist(
            &writes,
            &lease,
            &id,
            &title,
            activate,
            send_id,
            device.as_deref(),
        )
    })
    .await
    .unwrap_or_else(|_| failed())
}

fn no_route(method: &Method, path: &str) -> Response {
    refuse(StatusCode::NOT_FOUND, &format!("no route: {method} {path}"))
}

/// One conversation of a room: opened, changed or deleted.
pub(super) async fn one(
    State(writes): State<ConversationWrites>,
    Path((id, thread)): Path<(String, String)>,
    RawQuery(query): RawQuery,
    request: Request,
) -> Response {
    let method = request.method().clone();
    if !word(&id) || !word(&thread) {
        return no_route(&method, &format!("/api/groups/{id}/tasks/{thread}"));
    }
    match method {
        Method::POST => {
            let phone = device(request.extensions(), request.headers()).is_some();
            open(writes, id, thread, query, phone).await
        }
        Method::PATCH => change(writes, id, thread, request.into_body()).await,
        Method::DELETE => error(StatusCode::NOT_IMPLEMENTED, DELETES),
        method => no_route(&method, &format!("/api/groups/{id}/tasks/{thread}")),
    }
}

async fn open(
    writes: ConversationWrites,
    id: String,
    thread: String,
    query: Option<String>,
    phone: bool,
) -> Response {
    let Some(slot) = writes.slot() else {
        return busy();
    };
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        writes
            .with_lease(Lease::Write, |lease| {
                switch_room(&writes, lease, &id, &thread, query.as_deref(), phone)
            })
            .unwrap_or_else(busy)
    })
    .await
    .unwrap_or_else(|_| switch_failed())
}

enum SwitchReply {
    Settings,
    Page(usize),
    Full,
}

fn switch_room(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    id: &str,
    thread: &str,
    query: Option<&str>,
    companion: bool,
) -> Response {
    let workspace = &writes.app.workspace;
    let mut state = workspace.state.lock().expect("workspace lock");
    let (mut room, changed, reply) = {
        let Some(room) = state.snapshot["groups"]
            .as_array()
            .expect("validated rooms")
            .iter()
            .find(|room| room["id"] == id)
        else {
            return error(StatusCode::NOT_FOUND, "no such channel");
        };
        let raw = query.and_then(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .find(|(key, _)| key == "messages")
                .map(|(_, value)| value)
        });
        let reply = match raw.as_deref() {
            None => SwitchReply::Full,
            Some("0") => SwitchReply::Settings,
            Some(raw) => match message_limit(raw) {
                Some(limit) => SwitchReply::Page(limit),
                None => {
                    return error(
                        StatusCode::BAD_REQUEST,
                        "messages must be a non-negative whole number",
                    );
                }
            },
        };
        let Some(task) = room["tasks"]
            .as_array()
            .expect("validated room tasks")
            .iter()
            .find(|task| task["threadId"] == thread)
        else {
            return error(StatusCode::NOT_FOUND, "no such channel task");
        };
        let mut selected = settings(room);
        selected["threadId"] = json!(thread);
        let fields = selected.as_object_mut().expect("projected room");
        for key in ["pinnedCwd", "pinnedMessageId", "lastReadMessageId"] {
            match task.get(key) {
                Some(value) => {
                    fields.insert(key.into(), value.clone());
                }
                None => {
                    fields.remove(key);
                }
            }
        }
        (selected, room["threadId"] != thread, reply)
    };
    let history = &writes.history;
    let Ok(Some(page)) = history.page(thread, MESSAGE_PAGE_MAX, Anchor::Latest) else {
        return switch_failed();
    };
    let Ok(ReadPosition::Through(last_read)) = history.read_position(thread, None) else {
        return switch_failed();
    };
    projection::group_snapshot_page(&mut room, page);
    let first_event = if changed {
        limit_messages(&room, DEFAULT_PAGE)
    } else {
        settings(&room)
    };
    let tasks = room["tasks"].as_array_mut().expect("validated room tasks");
    let task = tasks
        .iter_mut()
        .find(|task| task["threadId"] == thread)
        .expect("validated room thread");
    task["unread"] = Value::Bool(false);
    if let Some(id) = &last_read {
        task["lastReadMessageId"] = json!(id);
    }
    room["unread"] = Value::Bool(tasks.iter().any(|task| task["unread"] == true));
    if let Some(id) = &last_read {
        room["lastReadMessageId"] = json!(id);
    }
    let read_event = settings(&room);
    let result = match reply {
        SwitchReply::Settings => read_event.clone(),
        SwitchReply::Page(limit) => limit_messages(&room, limit),
        SwitchReply::Full => {
            let mut result = read_event.clone();
            let Ok(full) = history.full(thread) else {
                return switch_failed();
            };
            result["messages"] = json!(full.messages);
            result["activeLeafId"] = json!(full.active_leaf_id);
            result
        }
    };
    if let Err(cause) = select_room_task(lease, id, thread, last_read.as_deref()) {
        eprintln!("fixture room selection failed: {cause}");
        return switch_failed();
    }

    let stored = state.snapshot["groups"]
        .as_array_mut()
        .expect("validated rooms")
        .iter_mut()
        .find(|room| room["id"] == id)
        .expect("room stable under lease");
    *stored = room;
    workspace.publish_frame(&mut state, "group", json!({ "group": first_event }));
    let notified = publish_read_notifications(
        workspace,
        &mut state,
        writes.writable.messages(),
        lease,
        thread,
    );
    workspace.publish_frame(&mut state, "group", json!({ "group": read_event }));
    drop(state);
    if let Err(cause) = notified {
        eprintln!("fixture room notification read failed: {cause}");
        return switch_failed();
    }
    let mut body = json!({ "group": result });
    if companion {
        omb_backend::companion::scrub(&mut body);
    }
    Json(body).into_response()
}

fn switch_failed() -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "couldn't switch that conversation",
    )
}

fn persist(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    id: &str,
    title: &str,
    activate: bool,
    send_id: Option<DesktopSendId>,
    device: Option<&str>,
) -> Response {
    let saved = match create_room_task(lease, id, title, activate, send_id, device) {
        Ok(RoomTaskSave::DirectMessage) => {
            return error(
                StatusCode::BAD_REQUEST,
                "bot-to-bot channels keep one canonical conversation",
            );
        }
        Ok(saved) => saved,
        Err(cause) if cause.kind() == io::ErrorKind::NotFound => {
            return error(StatusCode::NOT_FOUND, "no such channel");
        }
        Err(cause) => {
            eprintln!("fixture room task write failed: {cause}");
            return failed();
        }
    };
    let workspace = &writes.app.workspace;
    let mut state = workspace.state.lock().expect("workspace lock");
    let room = state.snapshot["groups"]
        .as_array_mut()
        .expect("validated rooms")
        .iter_mut()
        .find(|room| room["id"] == id)
        .expect("room is stable under the writer lease");
    let task = match saved {
        RoomTaskSave::Created(task) => serde_json::to_value(task).expect("room task wire values"),
        RoomTaskSave::Existing(thread) => {
            let Some(task) = room["tasks"]
                .as_array()
                .expect("validated room tasks")
                .iter()
                .find(|task| task["threadId"] == thread)
            else {
                return failed();
            };
            let mut task = task.clone();
            for field in ["working", "busyBotId"] {
                task.as_object_mut()
                    .expect("projected room task")
                    .remove(field);
            }
            return reply(
                StatusCode::OK,
                limit_messages(room, DEFAULT_PAGE),
                task,
                device,
            );
        }
        RoomTaskSave::DirectMessage => unreachable!("direct message was rejected"),
    };
    let mut projected_task = task.clone();
    projected_task["working"] = Value::Bool(false);
    projected_task["busyBotId"] = Value::Null;
    room["tasks"]
        .as_array_mut()
        .expect("validated room tasks")
        .insert(0, projected_task);
    if activate {
        room["threadId"] = task["threadId"].clone();
        projection::group_snapshot_page(room, Default::default());
    }
    let group = limit_messages(room, DEFAULT_PAGE);
    let event = if activate {
        group.clone()
    } else {
        settings(room)
    };
    workspace.publish_frame(&mut state, "group", json!({ "group": event }));
    reply(StatusCode::CREATED, group, task, device)
}

fn reply(status: StatusCode, group: Value, task: Value, device: Option<&str>) -> Response {
    let mut body = json!({ "group": group, "task": task });
    if device.is_some() {
        omb_backend::companion::scrub(&mut body);
    }
    (status, Json(body)).into_response()
}

fn busy() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "workspace write in progress",
    )
}

fn failed() -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "couldn't create that task",
    )
}

const DELETES: &str =
    "deleting a room's conversation is not ported to the Rust backend, so nothing was changed";
const UNSUPPORTED: &str = "unsupported channel thread setting";
const SETTINGS: [&str; 7] = [
    "title",
    "pinned",
    "turnTimeoutMinutes",
    "archivedAt",
    "closed",
    "owner",
    "pinnedMessageId",
];
const TITLE_MAX: usize = 80;
const READ_MAX: usize = 500;
const MAX_TURN_MINUTES: f64 = 1_440.0;

/// What the person is called in a conversation: the name of their profile.
fn person_name(lease: &WorkspaceLease) -> String {
    std::fs::read(lease.directory().join("config.json"))
        .ok()
        .and_then(|bytes| omb_backend::json_input::from_slice::<Value>(&bytes).ok())
        .and_then(|config| {
            config["profile"]["name"]
                .as_str()
                .map(trim)
                .map(str::to_owned)
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "User".to_owned())
}

/// `parseConversationTurnTimeout`.
fn turn_minutes(value: &Value) -> Result<Value, &'static str> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    value
        .as_f64()
        .filter(|minutes| minutes.fract() == 0.0 && (1.0..=MAX_TURN_MINUTES).contains(minutes))
        .map(|minutes| json!(minutes as u64))
        .ok_or(
            "Turn limit must be a whole number from 1 to 1,440, or null to use the group default.",
        )
}

/// `RoomThreadOwner` from the body: on one person's own server any id with a name is taken.
fn owner(value: &Value) -> Result<Value, &'static str> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    if !value.is_object() {
        return Err("owner must be an object or null");
    }
    let text = |key: &str, max: usize| {
        let text = trim(value[key].as_str().unwrap_or(""));
        let units: Vec<u16> = text.encode_utf16().take(max).collect();
        String::from_utf16_lossy(&units)
    };
    let (id, name) = (text("id", 128), text("name", 120));
    if id.is_empty() {
        return Err("owner.id must be a non-empty string");
    }
    if name.is_empty() {
        return Err("unknown thread owner");
    }
    let mut owner = json!({"id": id, "name": name});
    let email = text("email", 254);
    if !email.is_empty() {
        owner["email"] = json!(email);
    }
    Ok(owner)
}

/// The fields a change sets on the conversation (a null takes one off), or its 400.
fn changes(
    body: &Map<String, Value>,
    task: &Value,
    (now, person): (u64, &str),
    known: &dyn Fn(&str) -> io::Result<bool>,
) -> io::Result<Result<Map<String, Value>, &'static str>> {
    let mut out = Map::new();
    if body.is_empty() {
        return Ok(Err(UNSUPPORTED));
    }
    if body
        .get("closed")
        .is_some_and(|closed| !closed.is_boolean())
    {
        return Ok(Err("closed must be true or false"));
    }
    if body
        .get("pinned")
        .is_some_and(|pinned| !pinned.is_boolean())
    {
        return Ok(Err("pinned must be a boolean"));
    }
    if body.get("title").is_some_and(|title| !title.is_string()) {
        return Ok(Err("title must be a string"));
    }
    if let Some(id) = body.get("pinnedMessageId") {
        let pinned = match id {
            Value::Null => Value::Null,
            Value::String(id) if id.is_empty() => Value::Null,
            Value::String(id) if known(id)? => json!(id),
            _ => return Ok(Err("pinnedMessageId must belong to this thread")),
        };
        out.insert("pinnedMessageId".into(), pinned);
    }
    if let Some(at) = body.get("archivedAt") {
        if !at.is_null() && !at.as_f64().is_some_and(|at| at >= 0.0) {
            return Ok(Err("archivedAt must be a timestamp, or null to unarchive"));
        }
        out.insert("archivedAt".into(), at.clone());
    }
    for (key, read) in [
        ("owner", owner as fn(&Value) -> Result<Value, &'static str>),
        ("turnTimeoutMinutes", turn_minutes),
    ] {
        if let Some(value) = body.get(key) {
            match read(value) {
                Ok(value) => drop(out.insert(key.into(), value)),
                Err(words) => return Ok(Err(words)),
            }
        }
    }
    if let Some(pinned) = body.get("pinned") {
        let pinned = if pinned == true {
            json!(true)
        } else {
            Value::Null
        };
        out.insert("pinned".into(), pinned);
    }
    // Older clients echo the title with a pin or unpin request.
    if let Some(title) = body.get("title").and_then(Value::as_str)
        && (!body.contains_key("pinned") || task["title"] != title)
    {
        let units: Vec<u16> = trim(title).encode_utf16().take(TITLE_MAX).collect();
        let title = String::from_utf16_lossy(&units);
        let title = if title.is_empty() { "New task" } else { &title };
        out.insert("title".into(), json!(title));
        out.insert("titleMode".into(), json!("manual"));
    }
    if let Some(closed) = body.get("closed").and_then(Value::as_bool)
        && closed == task["closedAt"].is_null()
    {
        let (at, by) = if closed {
            (
                json!(now),
                json!({"kind": "person", "id": "owner", "name": person}),
            )
        } else {
            (Value::Null, Value::Null)
        };
        out.insert("closedAt".into(), at);
        out.insert("closedBy".into(), by);
    }
    Ok(Ok(out))
}

fn unsaved(cause: &io::Error) -> Response {
    eprintln!("a room's conversation was not saved: {cause}");
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "couldn't save that conversation",
    )
}

/// Sets fields on a conversation and, where it is the open one, on the room with it, and tells the apps.
fn save(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    (id, thread): (&str, &str),
    fields: &Map<String, Value>,
) -> io::Result<Option<Value>> {
    let workspace = &writes.app.workspace;
    let mut state = workspace.state.lock().expect("workspace lock");
    let Some(room) = state.snapshot["groups"]
        .as_array_mut()
        .expect("projected groups")
        .iter_mut()
        .find(|room| room["id"] == id)
    else {
        return Ok(None);
    };
    patch_room_task(lease, id, thread, fields)?;
    let open = room["threadId"] == thread;
    let Some(task) = room["tasks"]
        .as_array_mut()
        .and_then(|tasks| tasks.iter_mut().find(|task| task["threadId"] == thread))
    else {
        return Ok(None);
    };
    let patch: Vec<(&str, Value)> = fields
        .iter()
        .map(|(key, value)| (key.as_str(), value.clone()))
        .collect();
    set(task, &patch);
    let task = task.clone();
    let mut on_room: Vec<(&str, Value)> = Vec::new();
    if fields.contains_key("unread") {
        let unread = room["tasks"]
            .as_array()
            .is_some_and(|tasks| tasks.iter().any(|task| task["unread"] == true));
        on_room.push(("unread", json!(unread)));
    }
    for key in ["pinnedMessageId", "lastReadMessageId"] {
        if let Some(value) = fields.get(key).filter(|_| open) {
            on_room.push((key, value.clone()));
        }
    }
    if !on_room.is_empty() {
        patch_room(lease, id, |record| {
            set(record, &on_room);
            true
        })?;
        set(room, &on_room);
    }
    let shown = settings(room);
    writes.refresh_roster(
        state.snapshot["bots"].as_array().expect("projected bots"),
        state.snapshot["groups"]
            .as_array()
            .expect("projected groups"),
    );
    workspace.publish_frame(&mut state, "group", json!({ "group": shown }));
    Ok(Some(task))
}

async fn change(writes: ConversationWrites, id: String, thread: String, body: Body) -> Response {
    let body = match body_json(body).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let Some(slot) = writes.slot() else {
        return busy();
    };
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        writes
            .with_lease(Lease::Write, |lease| {
                change_under(&writes, lease, (&id, &thread), &body)
                    .unwrap_or_else(|cause| unsaved(&cause))
            })
            .unwrap_or_else(busy)
    })
    .await
    .unwrap_or_else(|_| failed())
}

fn room_of(writes: &ConversationWrites, id: &str) -> Option<Value> {
    let state = writes.app.workspace.state.lock().expect("workspace lock");
    state.snapshot["groups"]
        .as_array()?
        .iter()
        .find(|room| room["id"] == id)
        .map(settings)
}

fn task_of<'a>(room: &'a Value, thread: &str) -> Option<&'a Value> {
    room["tasks"]
        .as_array()?
        .iter()
        .find(|task| task["threadId"] == thread)
}

/// A conversation as the store has it, without what the server adds for the apps.
fn stored(mut task: Value) -> Value {
    if let Some(fields) = task.as_object_mut() {
        fields.shift_remove("working");
        fields.shift_remove("busyBotId");
    }
    task
}

fn change_under(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    (id, thread): (&str, &str),
    body: &Value,
) -> io::Result<Response> {
    let Some(room) = room_of(writes, id) else {
        return Ok(error(StatusCode::NOT_FOUND, "no such channel"));
    };
    if room["dm"] == true {
        return Ok(error(StatusCode::BAD_REQUEST, ONE_CONVERSATION));
    }
    let Some(body) = body.as_object() else {
        return Ok(error(StatusCode::BAD_REQUEST, "body must be a JSON object"));
    };
    if body.keys().any(|key| !SETTINGS.contains(&key.as_str())) {
        return Ok(error(StatusCode::BAD_REQUEST, UNSUPPORTED));
    }
    let Some(task) = task_of(&room, thread) else {
        return Ok(error(StatusCode::NOT_FOUND, "no such channel task"));
    };
    let known = |message: &str| {
        writes
            .history
            .full(thread)
            .map(|page| page.messages.iter().any(|row| row["id"] == message))
    };
    let person = person_name(lease);
    let fields = match changes(body, task, (now_ms(), &person), &known)? {
        Ok(fields) => fields,
        Err(words) => return Ok(error(StatusCode::BAD_REQUEST, words)),
    };
    let task = if fields.is_empty() {
        task.clone()
    } else {
        match save(writes, lease, (id, thread), &fields)? {
            Some(task) => task,
            None => return Ok(error(StatusCode::NOT_FOUND, "no such channel task")),
        }
    };
    Ok(answer(StatusCode::OK, json!({ "task": stored(task) })))
}

const ONE_CONVERSATION: &str = "bot-to-bot channels keep one canonical conversation";

/// `POST /api/groups/{id}/read`: one conversation, or several in one request.
pub(super) async fn read(
    State(writes): State<ConversationWrites>,
    Path(id): Path<String>,
    method: Method,
    body: Body,
) -> Response {
    if method != Method::POST {
        return no_route(&method, &format!("/api/groups/{id}/read"));
    }
    let Some(room) = room_of(&writes, &id) else {
        return error(StatusCode::NOT_FOUND, "no such room");
    };
    let body = match body_json(body).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let (threads, several) = match reads(&room, &body) {
        Ok(asked) => asked,
        Err(refusal) => return *refusal,
    };
    let Some(slot) = writes.slot() else {
        return busy();
    };
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        writes
            .with_lease(Lease::ReadMark, |lease| {
                for thread in &threads {
                    if let Err(cause) = mark(&writes, lease, &id, thread) {
                        return unsaved(&cause);
                    }
                }
                let Some(room) = room_of(&writes, &id) else {
                    return error(StatusCode::NOT_FOUND, "no such room");
                };
                let mut body = json!({ "group": room });
                if several {
                    body["read"] = json!(threads.len());
                }
                answer(StatusCode::OK, body)
            })
            .unwrap_or_else(busy)
    })
    .await
    .unwrap_or_else(|_| failed())
}

/// The conversations a body asks to mark, each once and only the room's own; whether it named several.
fn reads(room: &Value, body: &Value) -> Result<(Vec<String>, bool), Box<Response>> {
    if let Some(asked) = body["threadIds"].as_array() {
        if room["dm"] == true || asked.len() > READ_MAX || asked.iter().any(|id| !id.is_string()) {
            return Err(Box::new(error(
                StatusCode::BAD_REQUEST,
                "threadIds must be up to 500 of the room's threads",
            )));
        }
        let mut threads: Vec<String> = Vec::new();
        for id in asked.iter().filter_map(Value::as_str) {
            if task_of(room, id).is_some() && !threads.iter().any(|known| known == id) {
                threads.push(id.to_owned());
            }
        }
        return Ok((threads, true));
    }
    let asked = match &body["threadId"] {
        Value::Null => room["threadId"].as_str(),
        thread => thread.as_str(),
    };
    asked
        .filter(|thread| {
            if room["dm"] == true {
                room["threadId"] == *thread
            } else {
                task_of(room, thread).is_some()
            }
        })
        .map(|thread| (vec![thread.to_owned()], false))
        .ok_or_else(|| Box::new(error(StatusCode::NOT_FOUND, "no such channel task")))
}

fn mark(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    id: &str,
    thread: &str,
) -> io::Result<()> {
    let last = match writes.history.read_position(thread, None)? {
        ReadPosition::Through(last) => last,
        ReadPosition::Held => None,
    };
    let mut fields = Map::new();
    fields.insert("unread".into(), json!(false));
    if let Some(last) = last {
        fields.insert("lastReadMessageId".into(), json!(last));
    }
    let dm = room_of(writes, id).is_some_and(|room| room["dm"] == true);
    if dm {
        mark_direct(writes, lease, id, &fields)?;
    } else {
        save(writes, lease, (id, thread), &fields)?;
    }
    let workspace = &writes.app.workspace;
    let mut state = workspace.state.lock().expect("workspace lock");
    publish_read_notifications(
        workspace,
        &mut state,
        writes.writable.messages(),
        lease,
        thread,
    )
}

/// A one-to-one bot channel keeps its read state on the room itself.
fn mark_direct(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    id: &str,
    fields: &Map<String, Value>,
) -> io::Result<()> {
    let patch: Vec<(&str, Value)> = fields
        .iter()
        .map(|(key, value)| (key.as_str(), value.clone()))
        .collect();
    patch_room(lease, id, |record| {
        set(record, &patch);
        true
    })?;
    let workspace = &writes.app.workspace;
    let mut state = workspace.state.lock().expect("workspace lock");
    let Some(room) = state.snapshot["groups"]
        .as_array_mut()
        .expect("projected groups")
        .iter_mut()
        .find(|room| room["id"] == id)
    else {
        return Ok(());
    };
    set(room, &patch);
    let shown = settings(room);
    workspace.publish_frame(&mut state, "group", json!({ "group": shown }));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_changes(body: Value, task: Value) -> Result<Value, &'static str> {
        let known = |id: &str| Ok(id == "m1");
        changes(body.as_object().unwrap(), &task, (7, "Ann"), &known)
            .unwrap()
            .map(Value::Object)
    }

    #[test]
    fn a_change_is_read_field_by_field() {
        let task = json!({"threadId": "t", "title": "Old", "closedAt": 3});
        assert_eq!(
            read_changes(json!({"title": "  ", "pinned": true}), task.clone()),
            Ok(json!({"pinned": true, "title": "New task", "titleMode": "manual"}))
        );
        assert_eq!(
            read_changes(json!({"title": "Old", "pinned": false}), task.clone()),
            Ok(json!({"pinned": null}))
        );
        assert_eq!(
            read_changes(json!({"closed": false}), task.clone()),
            Ok(json!({"closedAt": null, "closedBy": null}))
        );
        assert_eq!(
            read_changes(json!({"closed": true}), task.clone()),
            Ok(json!({}))
        );
        assert_eq!(
            read_changes(json!({"closed": true}), json!({})),
            Ok(
                json!({"closedAt": 7, "closedBy": {"kind": "person", "id": "owner", "name": "Ann"}})
            )
        );
        assert_eq!(
            read_changes(
                json!({"pinnedMessageId": "m1", "archivedAt": 5}),
                task.clone()
            ),
            Ok(json!({"pinnedMessageId": "m1", "archivedAt": 5}))
        );
        for (body, words) in [
            (json!({}), "unsupported channel thread setting"),
            (json!({"pinned": 1}), "pinned must be a boolean"),
            (
                json!({"pinnedMessageId": "m2"}),
                "pinnedMessageId must belong to this thread",
            ),
            (
                json!({"archivedAt": -1}),
                "archivedAt must be a timestamp, or null to unarchive",
            ),
            (
                json!({"owner": {"id": " "}}),
                "owner.id must be a non-empty string",
            ),
            (json!({"owner": {"id": "p"}}), "unknown thread owner"),
        ] {
            assert_eq!(read_changes(body, task.clone()), Err(words));
        }
        assert!(read_changes(json!({"turnTimeoutMinutes": 1441}), task).is_err());
    }

    #[test]
    fn only_the_rooms_own_conversations_are_marked_read() {
        let room = json!({"threadId": "a", "tasks": [{"threadId": "a"}, {"threadId": "b"}]});
        let ask = |body: Value| reads(&room, &body).ok();
        assert_eq!(ask(json!({})), Some((vec!["a".to_owned()], false)));
        assert_eq!(
            ask(json!({"threadId": "b"})),
            Some((vec!["b".to_owned()], false))
        );
        assert_eq!(
            ask(json!({"threadIds": ["b", "x", "b"]})),
            Some((vec!["b".to_owned()], true))
        );
        for refused in [
            json!({"threadId": "x"}),
            json!({"threadId": 1}),
            json!({"threadIds": [1]}),
            json!({"threadIds": vec!["a"; 501]}),
        ] {
            assert_eq!(ask(refused), None);
        }
        let dm = json!({"dm": true, "threadId": "a", "tasks": []});
        assert!(reads(&dm, &json!({})).is_ok());
        assert!(reads(&dm, &json!({"threadIds": ["a"]})).is_err());
    }
}
