//! Changes to a room's own record, as pinned Node's `routes/room-holds.ts` and `routes/groups.ts` make them: the room, not
//! its conversation.

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};

use super::collab_gate::{Gate, Scope, gate};
use super::writable::{ConversationWrites, Gate as Lease, settings};

pub(in crate::workspace) mod records;
mod threads;

const MAX_BODY: usize = 1_000_000;
const TASK_BODY: usize = 8192;

fn answer(status: StatusCode, body: Value) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body.to_string(),
    )
        .into_response()
}

fn refuse(status: StatusCode, message: &str) -> Response {
    answer(status, json!({ "error": message }))
}

/// Pinned Node's `requiredScope` and which of these `companion/src/routes.ts` lets a paired phone make. A session without
/// the admin scope may rename a room in Node; here `PATCH` needs the admin scope whole.
fn rule(method: &Method, path: &str) -> (Scope, bool) {
    match path.strip_prefix("/api/groups").unwrap_or(path) {
        "" => (Scope::Client, *method == Method::POST),
        "/default" | "/cross-department" if *method == Method::POST => (Scope::Client, false),
        "/order" if *method == Method::PUT => (Scope::Admin, false),
        rest if of_conversation(method, rest) => (Scope::Client, true),
        rest => {
            let by_phone = if rest.ends_with("/holds") {
                Method::POST
            } else {
                Method::PATCH
            };
            (Scope::Admin, *method == by_phone)
        }
    }
}

/// `/{id}/read`, `/{id}/tasks` and `/{id}/tasks/{thread}` with a method pinned Node answers there.
fn of_conversation(method: &Method, rest: &str) -> bool {
    match rest.split('/').skip(2).collect::<Vec<_>>().as_slice() {
        ["read" | "tasks"] => *method == Method::POST,
        ["tasks", _] => matches!(*method, Method::POST | Method::PATCH | Method::DELETE),
        _ => false,
    }
}

fn gated(routes: Router<ConversationWrites>, writes: ConversationWrites) -> Router {
    let desktop = writes.app.desktop.clone();
    routes
        .with_state(writes)
        .layer(axum::middleware::from_fn_with_state(
            Gate { desktop, rule },
            gate,
        ))
}

fn conversations() -> Router<ConversationWrites> {
    Router::new()
        .route(
            "/api/groups/{id}/tasks",
            any(threads::create).layer(DefaultBodyLimit::max(TASK_BODY)),
        )
        .route(
            "/api/groups/{id}/tasks/{thread}",
            any(threads::one).layer(DefaultBodyLimit::max(TASK_BODY)),
        )
}

/// A room's conversations alone, for the server that keeps its other rooms' writes to itself.
#[cfg(feature = "contract-fixture")]
pub(super) fn conversation_router(writes: ConversationWrites) -> Router {
    gated(conversations(), writes)
}

pub(super) fn router(writes: ConversationWrites) -> Router {
    let routes = conversations()
        .route("/api/groups", any(records::rooms))
        .route("/api/groups/default", any(records::default_room))
        .route(
            "/api/groups/cross-department",
            any(records::cross_department),
        )
        .route("/api/groups/order", any(records::order))
        .route("/api/groups/{id}", any(records::one))
        .route("/api/groups/{id}/holds", any(hold))
        .route("/api/groups/{id}/read", any(threads::read))
        .route("/api/groups/{id}/setup", any(setup));
    gated(routes, writes)
}

async fn body_json(body: Body) -> Result<Value, Box<Response>> {
    let bytes = to_bytes(body, MAX_BODY + 1)
        .await
        .map_err(|_| Box::new(refuse(StatusCode::PAYLOAD_TOO_LARGE, "body too large")))?;
    if bytes.len() > MAX_BODY {
        return Err(Box::new(refuse(
            StatusCode::PAYLOAD_TOO_LARGE,
            "body too large",
        )));
    }
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    omb_backend::json_input::from_str::<Value>(&String::from_utf8_lossy(&bytes))
        .map_err(|_| Box::new(refuse(StatusCode::BAD_REQUEST, "invalid JSON body")))
}

fn word(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// `{"botId": "<room member id>", "held": true}`, and nothing else.
fn hold_body(body: &Value) -> Option<(&str, bool)> {
    let fields = body.as_object()?;
    let bot = fields.get("botId")?.as_str().filter(|bot| word(bot))?;
    let held = fields.get("held")?.as_bool()?;
    (fields.len() == 2).then_some((bot, held))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// `normalizeGroupDefaultResponder`, which every change to a room runs again.
fn normalized_responder(room: &Value) -> Value {
    let members: Vec<&str> = room["memberIds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let responder = &room["defaultResponder"];
    let is_member = |value: &Value| value.as_str().is_some_and(|id| members.contains(&id));
    match responder["kind"].as_str() {
        Some("everyone") => json!({ "kind": "everyone" }),
        Some("mentions") => json!({ "kind": "mentions" }),
        Some("auto") if is_member(&responder["fallbackBotId"]) => {
            json!({ "kind": "auto", "fallbackBotId": responder["fallbackBotId"] })
        }
        Some("auto") => json!({ "kind": "auto" }),
        Some("member") if is_member(&responder["botId"]) => {
            json!({ "kind": "member", "botId": responder["botId"] })
        }
        _ if members.is_empty() => json!({ "kind": "mentions" }),
        _ => json!({ "kind": "member", "botId": members[0] }),
    }
}

async fn hold(
    State(writes): State<ConversationWrites>,
    Path(id): Path<String>,
    method: Method,
    body: Body,
) -> Response {
    if method != Method::POST {
        return refuse(
            StatusCode::NOT_FOUND,
            &format!("no route: {method} /api/groups/{id}/holds"),
        );
    }
    let body = match body_json(body).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let Some((bot, held)) = hold_body(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            r#"body must be {"botId": "<room member id>", "held": true}"#,
        );
    };
    let bot = bot.to_owned();
    let Some(slot) = writes.slot() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        writes
            .with_lease(Lease::Write, |lease| {
                let workspace = &writes.app.workspace;
                let mut state = workspace.state.lock().expect("workspace lock");
                let Some(room) = state.snapshot["groups"]
                    .as_array_mut()
                    .expect("projected groups")
                    .iter_mut()
                    .find(|room| room["id"] == id)
                else {
                    return refuse(StatusCode::NOT_FOUND, "no such room");
                };
                if room["dm"] == true {
                    return refuse(
                        StatusCode::BAD_REQUEST,
                        "members of a bot-to-bot channel cannot be held",
                    );
                }
                if !room["memberIds"]
                    .as_array()
                    .is_some_and(|members| members.iter().any(|member| member == bot.as_str()))
                {
                    return refuse(
                        StatusCode::NOT_FOUND,
                        "that bot is not a member of this room",
                    );
                }
                let mut holds = room["holds"].as_object().cloned().unwrap_or_default();
                let changed = if held {
                    !holds.contains_key(&bot)
                        && holds.insert(bot.clone(), json!({ "at": now_ms() })).is_none()
                } else {
                    holds.shift_remove(&bot).is_some()
                };
                if !changed {
                    return answer(
                        StatusCode::OK,
                        json!({ "ok": true, "group": settings(room) }),
                    );
                }
                if held && (!room["busyBotId"].is_null() || room["working"] == true) {
                    return answer(
                        StatusCode::NOT_IMPLEMENTED,
                        json!({ "error": "holding a member of a room that is working is not ported to the Rust backend, so nothing was changed" }),
                    );
                }
                let mut next = room.clone();
                next["holds"] = Value::Object(holds);
                next["defaultResponder"] = normalized_responder(&next);
                let saved = omb_backend::registry::patch_room(lease, &id, |record| {
                    record["holds"] = next["holds"].clone();
                    record["defaultResponder"] = next["defaultResponder"].clone();
                    true
                });
                if let Err(cause) = saved {
                    eprintln!("could not save the room: {cause}");
                    return refuse(StatusCode::INTERNAL_SERVER_ERROR, "could not save the room");
                }
                *room = next.clone();
                let shown = settings(&next);
                workspace.publish_frame(&mut state, "group", json!({ "group": shown }));
                answer(StatusCode::OK, json!({ "ok": true, "group": shown }))
            })
            .unwrap_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())
    })
    .await
    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// `checkedGroupResponder`: the responder a body names, or none when it is not one or names a bot outside the room.
fn checked_responder(value: &Value, members: &[&str]) -> Option<Value> {
    let kind = value.as_object()?.get("kind")?.as_str()?;
    let member = |id: &Value| id.as_str().filter(|id| members.contains(id)).is_some();
    match kind {
        "everyone" | "mentions" => Some(json!({ "kind": kind })),
        "auto" => match &value["fallbackBotId"] {
            Value::Null => Some(json!({ "kind": "auto" })),
            id if member(id) => Some(json!({ "kind": "auto", "fallbackBotId": id })),
            _ => None,
        },
        "member" if member(&value["botId"]) => {
            Some(json!({ "kind": "member", "botId": value["botId"] }))
        }
        _ => None,
    }
}

/// `patchGroup` on one record: a null takes the field off.
fn set(room: &mut Value, patch: &[(&str, Value)]) {
    for (key, value) in patch {
        if value.is_null() {
            room.as_object_mut().expect("room").shift_remove(*key);
        } else {
            room[*key] = value.clone();
        }
    }
    room["defaultResponder"] = normalized_responder(room);
}

fn save(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    id: &str,
    patch: &[(&str, Value)],
) -> Response {
    let workspace = &writes.app.workspace;
    let mut state = workspace.state.lock().expect("workspace lock");
    let room = state.snapshot["groups"]
        .as_array_mut()
        .expect("projected groups")
        .iter_mut()
        .find(|room| room["id"] == id)
        .expect("room stable under lease");
    let mut next = room.clone();
    set(&mut next, patch);
    let saved = omb_backend::registry::patch_room(lease, id, |record| {
        set(record, patch);
        true
    });
    if let Err(cause) = saved {
        eprintln!("could not save the room: {cause}");
        return refuse(StatusCode::INTERNAL_SERVER_ERROR, "could not save the room");
    }
    *room = next.clone();
    let shown = settings(&next);
    workspace.publish_frame(&mut state, "group", json!({ "group": shown }));
    answer(StatusCode::OK, json!({ "group": shown }))
}

fn js_length(text: &str) -> usize {
    text.encode_utf16().count()
}

async fn setup(
    State(writes): State<ConversationWrites>,
    Path(id): Path<String>,
    method: Method,
    body: Body,
) -> Response {
    if method != Method::PATCH {
        return refuse(
            StatusCode::NOT_FOUND,
            &format!("no route: {method} /api/groups/{id}/setup"),
        );
    }
    let exists = {
        let state = writes.app.workspace.state.lock().expect("workspace lock");
        state.snapshot["groups"]
            .as_array()
            .expect("projected groups")
            .iter()
            .find(|room| room["id"] == id)
            .map(|room| {
                (
                    room["dm"] == true,
                    room["threadId"].as_str().map(str::to_owned),
                )
            })
    };
    let Some((dm, thread)) = exists else {
        return refuse(StatusCode::NOT_FOUND, "no such room");
    };
    if dm {
        return refuse(
            StatusCode::BAD_REQUEST,
            "direct-message channels do not have room setup",
        );
    }
    let body = match body_json(body).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    if body.is_null() {
        return refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Cannot read properties of null (reading 'action')",
        );
    }
    let action = match body["action"].as_str() {
        Some(action @ ("complete" | "skip")) => action.to_owned(),
        _ => {
            return refuse(StatusCode::BAD_REQUEST, "action must be complete or skip");
        }
    };
    let Some(slot) = writes.slot() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        writes
            .with_lease(Lease::Write, |lease| {
                let room = {
                    let state = writes.app.workspace.state.lock().expect("workspace lock");
                    state.snapshot["groups"]
                        .as_array()
                        .expect("projected groups")
                        .iter()
                        .find(|room| room["id"] == id)
                        .cloned()
                };
                let Some(room) = room else {
                    return refuse(StatusCode::NOT_FOUND, "no such room");
                };
                let thread = thread.unwrap_or_default();
                let talked = match writes
                    .history
                    .page(&thread, 1, super::history::Anchor::Latest)
                {
                    Ok(Some(page)) => !page.messages.is_empty(),
                    Ok(None) => false,
                    Err(_) => {
                        return refuse(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "could not read the room",
                        );
                    }
                };
                let set_up = |key: &str| !room[key].is_null();
                let settled = set_up("setupCompletedAt") || set_up("setupSkippedAt");
                if settled && (talked || action == "skip") {
                    return answer(StatusCode::OK, json!({ "group": settings(&room) }));
                }
                if talked {
                    return refuse(
                        StatusCode::CONFLICT,
                        "room setup must be finished before the first message",
                    );
                }
                let patch = if action == "complete" {
                    let cwd = match super::writable::task_create::checked_cwd(&body["cwd"]) {
                        Ok(cwd) => cwd,
                        Err(message) => return refuse(StatusCode::BAD_REQUEST, &message),
                    };
                    let Some(bulletin) = body["bulletin"].as_str() else {
                        return refuse(StatusCode::BAD_REQUEST, "bulletin must be a string");
                    };
                    if js_length(bulletin) > 12_000 {
                        return refuse(
                            StatusCode::BAD_REQUEST,
                            "bulletin must be at most 12000 characters",
                        );
                    }
                    let members: Vec<&str> = room["memberIds"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect();
                    let Some(responder) = checked_responder(&body["defaultResponder"], &members)
                    else {
                        return refuse(StatusCode::BAD_REQUEST, "invalid default responder");
                    };
                    let done = if set_up("setupCompletedAt") {
                        room["setupCompletedAt"].clone()
                    } else {
                        json!(now_ms())
                    };
                    vec![
                        ("cwd", cwd.map_or(Value::Null, Value::String)),
                        ("defaultResponder", responder),
                        ("bulletin", json!(bulletin)),
                        ("setupCompletedAt", done),
                    ]
                } else {
                    vec![("setupSkippedAt", json!(now_ms()))]
                };
                save(&writes, lease, &id, &patch)
            })
            .unwrap_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())
    })
    .await
    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}
