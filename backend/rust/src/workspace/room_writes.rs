//! Changes to a room's own record, as pinned Node's `routes/room-holds.ts` makes them: the room, not its conversation.

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Path, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use serde_json::{Value, json};

use super::collab_gate::{Gate, Scope, gate};
use super::writable::{ConversationWrites, Gate as Lease, settings};

const MAX_BODY: usize = 1_000_000;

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

/// Pinned Node's `requiredScope` and `companion/src/routes.ts`: an admin's, which a paired phone's device may also make.
fn rule(method: &Method, _: &str) -> (Scope, bool) {
    (Scope::Admin, *method == Method::POST)
}

pub(super) fn router(writes: ConversationWrites) -> Router {
    let desktop = writes.app.desktop.clone();
    Router::new()
        .route("/api/groups/{id}/holds", any(hold))
        .with_state(writes)
        .layer(axum::middleware::from_fn_with_state(
            Gate { desktop, rule },
            gate,
        ))
}

async fn body_json(body: Body) -> Result<Value, Response> {
    let bytes = to_bytes(body, MAX_BODY + 1)
        .await
        .map_err(|_| refuse(StatusCode::PAYLOAD_TOO_LARGE, "body too large"))?;
    if bytes.len() > MAX_BODY {
        return Err(refuse(StatusCode::PAYLOAD_TOO_LARGE, "body too large"));
    }
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    omb_backend::json_input::from_str::<Value>(&String::from_utf8_lossy(&bytes))
        .map_err(|_| refuse(StatusCode::BAD_REQUEST, "invalid JSON body"))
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
        Err(response) => return response,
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
