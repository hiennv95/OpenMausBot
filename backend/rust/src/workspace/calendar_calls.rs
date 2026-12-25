use super::admin_caller::{Caller, reader, writer};
use super::{CompanionRead, folder};
use crate::desktop::Desktop;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use omb_backend::calendar_calls::{Calls, FILE, audience_conflict, paired_device_attachments};
use omb_backend::registry::{Part, read_leased_part};
use omb_backend::routines::schedule::Refused;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::io;
use std::sync::Arc;
use tokio::sync::Mutex;

const MAX_REQUEST_BODY: usize = 1_000_000;
const MAX_FILE: usize = 64 * 1024 * 1024;
const ATTACHMENTS_ON_COMPUTER: &str = "a call's attachments are added on your computer";

#[derive(Clone)]
struct CallsState {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    held: Arc<Mutex<Option<Calls>>>,
}

/// `/api/calendar-calls`: list, schedule, change and delete. Nothing here places a call when one falls due.
pub(super) fn router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    let state = CallsState {
        desktop,
        lease,
        held: Arc::new(Mutex::new(None)),
    };
    Router::new()
        .route("/api/calendar-calls", any(serve))
        .route("/api/calendar-calls/{*rest}", any(serve))
        .with_state(state)
}

fn answer(status: StatusCode, body: &Value) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        omb_backend::webhooks::js_json::stringify(body),
    )
        .into_response()
}

fn error(status: StatusCode, words: &str) -> Response {
    answer(status, &json!({ "error": words }))
}

fn refused(refusal: Refused) -> Response {
    match refusal {
        Refused::Status(status, words) => error(
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST),
            &words,
        ),
        Refused::Unsupported(what) => error(
            StatusCode::NOT_IMPLEMENTED,
            &format!("This backend does not support scheduled calls with {what} yet"),
        ),
    }
}

fn unavailable() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "Scheduled calls could not be read or saved",
    )
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

/// Node reads the body inside the route's `try`, so a body it cannot read is answered 400 whatever its own status.
async fn request_json(body: Body) -> Result<Value, Box<Response>> {
    let bytes = to_bytes(body, MAX_REQUEST_BODY + 1)
        .await
        .ok()
        .filter(|bytes| bytes.len() <= MAX_REQUEST_BODY)
        .ok_or_else(|| Box::new(error(StatusCode::BAD_REQUEST, "body too large")))?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    omb_backend::json_input::from_str::<Value>(&String::from_utf8_lossy(&bytes))
        .map_err(|_| Box::new(error(StatusCode::BAD_REQUEST, "invalid JSON body")))
}

fn bots(lease: &WorkspaceLease) -> io::Result<Vec<Value>> {
    let bots = read_leased_part(lease, Part::Bots).map_err(|_| io::Error::other("roster"))?;
    Ok(bots
        .as_array()
        .into_iter()
        .flatten()
        .filter(|bot| !omb_backend::routines::object::truthy(bot.get("home")))
        .cloned()
        .collect())
}

fn save(lease: &WorkspaceLease, calls: &Calls) -> io::Result<()> {
    let root = lease.open_root()?;
    folder::write_private_atomic(
        &root,
        FILE,
        ".calendar-calls.json.",
        calls.file_text().as_bytes(),
    )
}

fn load(lease: &WorkspaceLease, now: f64) -> io::Result<Calls> {
    lease.ensure_current()?;
    let root = lease.open_root()?;
    let text = match folder::read(&root, FILE, MAX_FILE) {
        Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let (calls, migrated) = Calls::load(text.as_deref(), now, &jiff::tz::TimeZone::system());
    if migrated {
        let _ = save(lease, &calls);
    }
    Ok(calls)
}

enum Target {
    List,
    One(String),
    Room(String),
    Other,
}

fn word(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn target(path: &str) -> Target {
    if path == "/api/calendar-calls" {
        return Target::List;
    }
    let Some(rest) = path.strip_prefix("/api/calendar-calls/") else {
        return Target::Other;
    };
    match rest.split_once('/') {
        None if word(rest) => Target::One(rest.to_owned()),
        Some((id, "room")) if word(id) => Target::Room(id.to_owned()),
        _ => Target::Other,
    }
}

async fn serve(
    State(state): State<CallsState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    body: Body,
) -> Response {
    let caller = if method == Method::GET {
        reader(&state.desktop, &headers, &companion)
    } else {
        writer(&state.desktop, &headers, &companion)
    };
    let caller = match caller {
        Ok(caller) => caller,
        Err(refusal) => return *refusal,
    };
    let response = handle(&state, &caller, &method, uri.path(), body).await;
    caller.respond(response)
}

async fn handle(
    state: &CallsState,
    caller: &Caller,
    method: &Method,
    path: &str,
    body: Body,
) -> Response {
    let missing = || error(StatusCode::NOT_FOUND, "no such scheduled call");
    let no_route = || error(StatusCode::NOT_FOUND, &format!("no route: {method} {path}"));
    let target = target(path);
    let known = matches!(
        (method, &target),
        (&Method::GET | &Method::POST, Target::List)
            | (&Method::PATCH | &Method::DELETE, Target::One(_))
            | (&Method::POST, Target::Room(_))
    );
    if !known {
        return no_route();
    }
    let mut held = state.held.lock().await;
    let lease = state.lease.lock().await;
    let now = now_ms();
    if held.is_none() {
        match load(&lease, now) {
            Ok(calls) => *held = Some(calls),
            Err(_) => return unavailable(),
        }
    }
    let calls = held.as_mut().expect("loaded");
    let zone = jiff::tz::TimeZone::system();
    match target {
        Target::List if *method == Method::GET => {
            answer(StatusCode::OK, &json!({ "calls": calls.list() }))
        }
        Target::List => {
            let body = match request_json(body).await {
                Ok(body) => body,
                Err(response) => return *response,
            };
            if caller.phone() && paired_device_attachments(&body) {
                return error(StatusCode::FORBIDDEN, ATTACHMENTS_ON_COMPUTER);
            }
            let Ok(roster) = bots(&lease) else {
                return unavailable();
            };
            if let Err(refusal) = audience_conflict(&body, &roster) {
                return refused(refusal);
            }
            let exists = |id: &str| roster.iter().any(|bot| bot["id"] == id);
            let mut next = calls.clone();
            let id = uuid::Uuid::new_v4().to_string();
            match next.create(&body, id, now, &zone, &exists) {
                Ok(call) => {
                    if save(&lease, &next).is_err() {
                        return unavailable();
                    }
                    *calls = next;
                    answer(StatusCode::CREATED, &json!({ "call": call }))
                }
                Err(refusal) => refused(refusal),
            }
        }
        Target::Room(id) => match calls.get(&id) {
            None => missing(),
            Some(call) if call["botIds"].as_array().map_or(0, Vec::len) < 2 => error(
                StatusCode::BAD_REQUEST,
                "single-bot events open that bot's chat directly",
            ),
            Some(_) => refused(Refused::Unsupported("their own room")),
        },
        Target::One(id) if *method == Method::PATCH => {
            if calls.get(&id).is_none() {
                return missing();
            }
            let body = match request_json(body).await {
                Ok(body) => body,
                Err(response) => return *response,
            };
            if caller.phone() && paired_device_attachments(&body) {
                return error(StatusCode::FORBIDDEN, ATTACHMENTS_ON_COMPUTER);
            }
            let Ok(roster) = bots(&lease) else {
                return unavailable();
            };
            if let Err(refusal) = audience_conflict(&body, &roster) {
                return refused(refusal);
            }
            let exists = |id: &str| roster.iter().any(|bot| bot["id"] == id);
            let mut next = calls.clone();
            match next.update(&id, &body, now, &zone, &exists) {
                Ok(None) => missing(),
                Ok(Some(call)) => {
                    if save(&lease, &next).is_err() {
                        return unavailable();
                    }
                    *calls = next;
                    answer(StatusCode::OK, &json!({ "call": call }))
                }
                Err(refusal) => refused(refusal),
            }
        }
        Target::One(id) => {
            let mut next = calls.clone();
            if !next.remove(&id) {
                return missing();
            }
            if save(&lease, &next).is_err() {
                return unavailable();
            }
            *calls = next;
            answer(StatusCode::OK, &json!({ "ok": true }))
        }
        Target::Other => no_route(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_match_node_s_patterns() {
        assert!(matches!(target("/api/calendar-calls"), Target::List));
        assert!(matches!(target("/api/calendar-calls/a-1_b"), Target::One(id) if id == "a-1_b"));
        assert!(matches!(target("/api/calendar-calls/a/room"), Target::Room(id) if id == "a"));
        for other in [
            "/api/calendar-calls/",
            "/api/calendar-calls/a.b",
            "/api/calendar-calls/a/b",
            "/api/calendar-calls/a/room/x",
        ] {
            assert!(matches!(target(other), Target::Other), "{other}");
        }
    }
}
