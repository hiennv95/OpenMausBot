use super::{ConversationWrites, Gate, error};
use crate::workspace::history::NotificationEdit;
use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::json;

pub(super) async fn read_one(
    State(writes): State<ConversationWrites>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    write(writes, &headers, move || {
        let path = uri.path();
        let id = path
            .strip_prefix("/api/notifications/")
            .and_then(|tail| tail.strip_suffix("/read"))
            .filter(|id| {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            })
            .ok_or_else(|| {
                Box::new(
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({ "error": format!("no route: POST {path}") })),
                    )
                        .into_response(),
                )
            })?;
        Ok(NotificationEdit::ReadOne(id.to_owned()))
    })
    .await
}

pub(super) async fn read_all(
    State(writes): State<ConversationWrites>,
    headers: HeaderMap,
) -> Response {
    write(writes, &headers, || Ok(NotificationEdit::ReadAll)).await
}

pub(super) async fn clear(
    State(writes): State<ConversationWrites>,
    headers: HeaderMap,
    Query(query): Query<Vec<(String, String)>>,
) -> Response {
    write(writes, &headers, move || {
        let before = query.iter().find(|(key, _)| key == "before");
        let before = match before {
            None => f64::INFINITY,
            Some((_, raw)) => finite_number(raw).ok_or_else(|| {
                Box::new(error(
                    StatusCode::BAD_REQUEST,
                    "before must be a time in milliseconds",
                ))
            })?,
        };
        Ok(NotificationEdit::ClearBefore(before))
    })
    .await
}

async fn write(
    writes: ConversationWrites,
    headers: &HeaderMap,
    command: impl FnOnce() -> Result<NotificationEdit<'static>, Box<Response>>,
) -> Response {
    if let Err(refusal) = writes.app.desktop.authorize_write(headers) {
        return crate::protocol::refusal_response(refusal);
    }
    let edit = match command() {
        Ok(command) => command,
        Err(response) => return *response,
    };
    let Some(slot) = writes.slot() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let single = matches!(edit, NotificationEdit::ReadOne(_));
        match writes.with_lease(Gate::Write, |lease| {
            writes.writable.messages().edit_notifications(lease, edit)
        }) {
            Some(Ok(ids)) if single && ids.is_empty() => (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "error": "no such notification",
                    "errorKey": "serverError.notification.missing",
                })),
            )
                .into_response(),
            Some(Ok(_)) => Json(json!({ "ok": true })).into_response(),
            Some(Err(_)) => failed(),
            None => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        }
    })
    .await
    .unwrap_or_else(|_| failed())
}

fn finite_number(raw: &str) -> Option<f64> {
    let raw = raw.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'));
    if raw.is_empty() {
        return Some(0.0);
    }
    let radix = match raw.as_bytes() {
        [b'0', b'x' | b'X', ..] => Some(16),
        [b'0', b'o' | b'O', ..] => Some(8),
        [b'0', b'b' | b'B', ..] => Some(2),
        _ => None,
    };
    let value = if let Some(radix) = radix {
        let digits = raw.get(2..).filter(|digits| !digits.is_empty())?;
        digits.chars().try_fold(0.0, |value, digit| {
            Some(value * f64::from(radix) + f64::from(digit.to_digit(radix)?))
        })?
    } else {
        raw.parse::<f64>().ok()?
    };
    value.is_finite().then_some(value)
}

fn failed() -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "couldn't update notifications",
    )
}
