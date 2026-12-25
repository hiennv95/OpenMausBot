use super::folder;
use crate::desktop::Desktop;
use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use omb_backend::icloud_calendar::{
    ACCOUNT_FILE, Account, CONNECT_INPUT_REFUSAL, KEY_FILE, connect_refusal, key_from_file, open,
    parse_account, parse_connect_request,
};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Mutex;

const MAX_BODY: usize = 8_192;
const MAX_SEALED: usize = 64 * 1024;

#[derive(Clone)]
struct ICloudRoutes {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    warned: Arc<AtomicBool>,
}

pub(super) fn router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    Router::new()
        .route("/api/icloud-calendar", any(serve))
        .with_state(ICloudRoutes {
            desktop,
            lease,
            warned: Arc::default(),
        })
}

fn answer(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn unavailable() -> Response {
    answer(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({ "error": "iCloud Calendar could not be read or saved" }),
    )
}

/// `new Date(ms).toISOString()`; None where Node's would throw.
fn iso(ms: f64) -> Option<String> {
    let whole = ms.trunc();
    if !whole.is_finite() || whole.abs() > 8.64e15 {
        return None;
    }
    let at = jiff::Timestamp::from_millisecond(whole as i64).ok()?;
    Some(at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
}

/// `ICloudCalendarStore.get`: an unreadable file or key reads as no sign-in, with one warning per process.
fn account(routes: &ICloudRoutes, lease: &WorkspaceLease) -> io::Result<Option<Account>> {
    lease.ensure_current()?;
    let root = lease.open_root()?;
    let sealed = match folder::read(&root, ACCOUNT_FILE, MAX_SEALED) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) if error.kind() == io::ErrorKind::FileTooLarge => Vec::new(),
        Err(error) => return Err(error),
    };
    let key = folder::read(&root, KEY_FILE, 4_096)
        .ok()
        .and_then(|bytes| key_from_file(&String::from_utf8_lossy(&bytes)));
    let opened = key
        .and_then(|key| open(&sealed, &key))
        .and_then(|plain| parse_account(&plain));
    if opened.is_none() && !routes.warned.swap(true, Ordering::Relaxed) {
        eprintln!("iCloud Calendar: the saved sign-in could not be opened; connect it again");
    }
    Ok(opened)
}

fn status(account: Option<&Account>) -> Option<Value> {
    let Some(account) = account else {
        return Some(json!({ "state": "signed-out" }));
    };
    let mut view = serde_json::Map::new();
    view.insert("appleId".into(), json!(account.apple_id));
    view.insert("connectedAt".into(), json!(iso(account.connected_at)?));
    if let Some(problem) = &account.problem {
        view.insert("problem".into(), json!(problem));
    }
    Some(json!({ "state": "connected", "account": view }))
}

fn status_answer(account: Option<&Account>) -> Response {
    match status(account) {
        Some(body) => answer(StatusCode::OK, body),
        None => answer(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": "Invalid time value" }),
        ),
    }
}

async fn body_json(body: Body) -> Result<Value, Box<Response>> {
    let too_large = || {
        answer(
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({ "error": "body too large" }),
        )
    };
    let bytes = to_bytes(body, MAX_BODY + 1)
        .await
        .map_err(|_| too_large())?;
    if bytes.len() > MAX_BODY {
        return Err(Box::new(too_large()));
    }
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    omb_backend::json_input::from_str::<Value>(&String::from_utf8_lossy(&bytes))
        .map_err(|_| {
            answer(
                StatusCode::BAD_REQUEST,
                json!({ "error": "invalid JSON body" }),
            )
        })
        .map_err(Box::new)
}

async fn serve(
    State(routes): State<ICloudRoutes>,
    method: Method,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let authorized = if method == Method::GET {
        routes.desktop.authorize_read(&headers).map(|_| ())
    } else {
        routes.desktop.authorize_write(&headers)
    };
    if let Err(refusal) = authorized {
        return crate::protocol::refusal_response(refusal);
    }
    match method {
        Method::GET => {
            let lease = routes.lease.lock().await;
            match account(&routes, &lease) {
                Ok(account) => status_answer(account.as_ref()),
                Err(_) => unavailable(),
            }
        }
        Method::DELETE => {
            let lease = routes.lease.lock().await;
            let removed = account(&routes, &lease).and_then(|account| {
                if account.is_some() {
                    folder::remove(&lease.open_root()?, ACCOUNT_FILE)?;
                }
                Ok(())
            });
            match removed {
                Ok(()) => status_answer(None),
                Err(_) => unavailable(),
            }
        }
        Method::POST => {
            let json_body = headers
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.to_ascii_lowercase().starts_with("application/json"));
            if !json_body {
                return answer(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    json!({ "error": "content-type must be application/json" }),
                );
            }
            let body = match body_json(body).await {
                Ok(body) => body,
                Err(response) => return *response,
            };
            let Some(request) = parse_connect_request(&body) else {
                return answer(
                    StatusCode::BAD_REQUEST,
                    json!({ "error": CONNECT_INPUT_REFUSAL }),
                );
            };
            if let Some(refusal) = connect_refusal(&request) {
                return answer(StatusCode::OK, json!({ "ok": false, "error": refusal }));
            }
            answer(
                StatusCode::NOT_IMPLEMENTED,
                json!({ "error": "This backend does not sign in to iCloud Calendar yet, so nothing was saved." }),
            )
        }
        _ => answer(
            StatusCode::METHOD_NOT_ALLOWED,
            json!({ "error": "method not allowed" }),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connected_at_reads_as_node_prints_it() {
        assert_eq!(iso(0.0).as_deref(), Some("1970-01-01T00:00:00.000Z"));
        assert_eq!(
            iso(1_766_656_800_123.9).as_deref(),
            Some("2025-12-25T10:00:00.123Z")
        );
        assert_eq!(iso(8.64e15 + 1.0), None);
    }
}
