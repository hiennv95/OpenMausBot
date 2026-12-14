use super::{
    TaskWrites, error, invalid_send_id, parse_send_id, publish_read_notifications, settings,
};
use crate::workspace::{
    DEFAULT_PAGE, MESSAGE_PAGE_MAX,
    history::{Anchor, ReadPosition},
    message_limit, projection,
    snapshot_cache::limit_messages,
};
use axum::body::Bytes;
use axum::extract::{FromRequest, Path, RawQuery, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use omb_backend::companion::direct::origin::{CompanionRoomTask, scrub};
use omb_backend::registry::{DesktopSendId, RoomTaskSave, create_room_task, select_room_task};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::io;

pub(super) async fn create(
    State(writes): State<TaskWrites>,
    Path(id): Path<String>,
    companion: Option<Extension<CompanionRoomTask>>,
    request: Request,
) -> Response {
    let device = match caller(&writes, request.headers(), companion) {
        Ok(device) => device,
        Err(refusal) => return crate::protocol::refusal_response(refusal),
    };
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
        return invalid_send_id();
    };
    let Ok(permit) = writes.pending.clone().try_acquire_owned() else {
        return busy();
    };
    let lease = writes.lease.clone().lock_owned().await;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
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

fn caller(
    writes: &TaskWrites,
    headers: &HeaderMap,
    companion: Option<Extension<CompanionRoomTask>>,
) -> Result<Option<String>, crate::desktop::Refusal> {
    if let Some(Extension(companion)) = companion {
        Ok(Some(companion.device().to_owned()))
    } else {
        match writes.app.desktop.authorize_fixture_mutation(headers) {
            Ok(crate::desktop::FixturePeer::Local) => Ok(None),
            Ok(crate::desktop::FixturePeer::Companion) => Ok(Some(
                headers["x-openmausbot-companion-device"]
                    .to_str()
                    .expect("verified companion device")
                    .to_owned(),
            )),
            Err(refusal) => Err(refusal),
        }
    }
}

pub(super) async fn switch(
    State(writes): State<TaskWrites>,
    Path((id, thread)): Path<(String, String)>,
    RawQuery(query): RawQuery,
    companion: Option<Extension<CompanionRoomTask>>,
    headers: HeaderMap,
) -> Response {
    let device = match caller(&writes, &headers, companion) {
        Ok(device) => device,
        Err(refusal) => return crate::protocol::refusal_response(refusal),
    };
    let Ok(permit) = writes.pending.clone().try_acquire_owned() else {
        return busy();
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        writes
            .live
            .with_write_lease(&writes.lease, |lease| {
                switch_room(
                    &writes,
                    lease,
                    &id,
                    &thread,
                    query.as_deref(),
                    device.is_some(),
                )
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
    writes: &TaskWrites,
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
    let history = &writes
        .app
        .snapshot_history
        .as_ref()
        .expect("stored workspace")
        .history;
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
        writes.conversation.writable.messages(),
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
        scrub(&mut body);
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
    writes: &TaskWrites,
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
        scrub(&mut body);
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
