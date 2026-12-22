use super::{Reads, error};
use crate::workspace::{CompanionRead, folder, now_ms, own_home};
use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json, http::HeaderMap};
use omb_backend::bot_link::{self, Record, Switch, Word};
use serde_json::{Value, json};
use std::io;

const SWITCH_SHAPE: &str = "send { on: true, origin, token, name, cloud: { id, name } }, { on: true, kind, origin, token, name, peer: { id, name }, environmentId }, { on: false, peer? }, { tunnel: \"up\" | \"down\", peer } or { cloud: \"asleep\" | \"awake\", origin }";
const NOT_OWN: &str =
    "This place is no longer one person's own, so its links to that person's other places ended.";
const NOT_SERVED: &str = "This server does not serve that part of the link to the person's other places yet. Nothing was changed.";

struct Facts {
    linked: bool,
    ended: Vec<bot_link::Ended>,
    one_owner: bool,
    single: bool,
}

fn facts(reads: &Reads, lease: &omb_backend::workspace_lease::WorkspaceLease) -> io::Result<Facts> {
    lease.ensure_current()?;
    let root = lease.open_root()?;
    let now = now_ms()?;
    let read = |name: &str, limit: usize| match folder::read(&root, name, limit) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    };
    let linked = match read(bot_link::STATE_FILE, bot_link::STATE_MAX_BYTES) {
        Ok(None) => false,
        Ok(Some(bytes)) => {
            bot_link::record(&bytes, reads.app.desktop.environment_id()) == Record::Linked
        }
        Err(_) => true,
    };
    let ended = read(bot_link::ENDED_FILE, bot_link::ENDED_MAX_BYTES)
        .ok()
        .flatten()
        .map_or_else(Vec::new, |bytes| bot_link::ended(&bytes, now));
    Ok(Facts {
        linked,
        ended,
        one_owner: own_home::one_owner(&root)?,
        single: own_home::takes_move(&root, now)?,
    })
}

async fn json_body(body: Body, limit: usize) -> Result<Value, Response> {
    let bytes = to_bytes(body, limit)
        .await
        .map_err(|_| error(StatusCode::PAYLOAD_TOO_LARGE, "body too large"))?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    omb_backend::json_input::from_str(&String::from_utf8_lossy(&bytes))
        .map_err(|_| error(StatusCode::BAD_REQUEST, "invalid JSON body"))
}

fn status(facts: &Facts) -> Response {
    let mut origins: Vec<&str> = Vec::new();
    for ended in &facts.ended {
        if !origins.contains(&ended.origin.as_str()) {
            origins.push(&ended.origin);
        }
    }
    let body = if origins.is_empty() {
        json!({"on": false})
    } else {
        json!({"on": false, "ended": origins})
    };
    Json(body).into_response()
}

fn forbidden(message: &'static str) -> Response {
    error(StatusCode::FORBIDDEN, message)
}

async fn switch(facts: &Facts, body: Body) -> Response {
    let value = match json_body(body, 16 * 1024).await {
        Ok(value) => value,
        Err(refusal) => return refusal,
    };
    let Some(switch) = bot_link::switch(&value) else {
        return error(StatusCode::BAD_REQUEST, SWITCH_SHAPE);
    };
    match switch {
        Switch::Tunnel | Switch::Off => status(facts),
        Switch::Word {
            word,
            origin,
            heard,
        } => {
            if word == Word::Awake
                && heard
                && facts.ended.iter().any(|ended| ended.origin == origin)
            {
                return error(StatusCode::NOT_IMPLEMENTED, NOT_SERVED);
            }
            status(facts)
        }
        Switch::Cloud { origin } => {
            if !bot_link::cloud_origin_allowed(&origin) {
                return error(
                    StatusCode::BAD_REQUEST,
                    "The Cloud's address must be https.",
                );
            }
            error(StatusCode::NOT_IMPLEMENTED, NOT_SERVED)
        }
        Switch::Other {
            origin,
            place_matches,
            via,
        } => {
            if !place_matches {
                return error(
                    StatusCode::BAD_REQUEST,
                    "That place is not the one this link was made for.",
                );
            }
            if !bot_link::link_origin_allowed(&origin) {
                return error(
                    StatusCode::BAD_REQUEST,
                    "That place's address must be https, this computer's own, or one inside your Tailscale network.",
                );
            }
            if via && !(origin.starts_with("http://") && bot_link::cloud_origin_allowed(&origin)) {
                return error(
                    StatusCode::BAD_REQUEST,
                    "An SSH tunnel's address is this computer's own.",
                );
            }
            error(StatusCode::NOT_IMPLEMENTED, NOT_SERVED)
        }
    }
}

async fn pair(facts: &Facts, phone: bool, method: &Method, body: Body) -> Response {
    if !(phone && facts.one_owner) {
        return forbidden("Only this place's owner can link their computer to it.");
    }
    if *method == Method::DELETE {
        return Json(json!({"ok": true})).into_response();
    }
    if *method != Method::POST {
        return error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    if !facts.single {
        return forbidden(NOT_OWN);
    }
    let value = match json_body(body, 16 * 1024).await {
        Ok(value) => value,
        Err(refusal) => return refusal,
    };
    let Some(pair) = bot_link::pair(&value) else {
        return error(
            StatusCode::BAD_REQUEST,
            "send { computer: { id, name }, name }",
        );
    };
    if !pair.has_kind {
        return error(
            StatusCode::BAD_REQUEST,
            "send { computer: { id, name }, name, kind: \"computer\" | \"server\" }: say what kind of place is asking.",
        );
    }
    if pair.invite {
        return forbidden("Only My Cloud makes a one-time pairing for a server.");
    }
    error(StatusCode::NOT_IMPLEMENTED, NOT_SERVED)
}

pub(super) async fn serve(
    State(reads): State<Reads>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    body: Body,
) -> Response {
    let phone = match super::move_state::authorize(&reads, &headers, &method, companion.is_some()) {
        Ok(phone) => phone,
        Err(refusal) => return *refusal,
    };
    let path = uri.path().to_owned();
    let mut response = match path.as_str() {
        "/api/bot-link/dial" => {
            forbidden("Only a server of the person's own links My Cloud this way.")
        }
        "/api/bot-link/commands" => forbidden(
            "Only a server or a Cloud of the person's own keeps which places may run commands on it.",
        ),
        "/api/bot-link" | "/api/bot-link/bots" | "/api/bot-link/pair" | "/api/bot-link/sync"
        | "/api/bot-link/file" => {
            let lease = reads.lease.clone().lock_owned().await;
            let asked = reads.clone();
            match tokio::task::spawn_blocking(move || facts(&asked, &lease)).await {
                Ok(Ok(facts)) if facts.linked => error(StatusCode::NOT_IMPLEMENTED, NOT_SERVED),
                Ok(Ok(facts)) => route(&facts, &path, phone, &method, body).await,
                _ => error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "The link to the person's other places could not be read.",
                ),
            }
        }
        _ => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": format!("no route: {method} {path}")})),
        )
            .into_response(),
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn route(facts: &Facts, path: &str, phone: bool, method: &Method, body: Body) -> Response {
    match path {
        "/api/bot-link/bots" => {
            if phone {
                return forbidden("Only the app on this computer lists its other places' bots.");
            }
            if *method != Method::GET {
                return error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
            }
            Json(json!({"bots": []})).into_response()
        }
        "/api/bot-link" => {
            if phone {
                return forbidden(
                    "Only the app on this computer can turn the link to the Cloud on or off.",
                );
            }
            match *method {
                Method::GET => status(facts),
                Method::PUT => switch(facts, body).await,
                _ => error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed"),
            }
        }
        "/api/bot-link/pair" => pair(facts, phone, method, body).await,
        _ => forbidden("This link is off. Turn it on again in the app."),
    }
}
