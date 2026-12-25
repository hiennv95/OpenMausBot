use super::{CompanionRead, ReadGrant, provider_settings, workspace_grant};
use crate::desktop::Desktop;
use axum::body::to_bytes;
use axum::extract::{Extension, Request, State};
use axum::http::{
    HeaderMap, HeaderValue, Method, StatusCode,
    header::{CACHE_CONTROL, CONTENT_TYPE},
};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
#[cfg(feature = "companion-direct")]
use omb_backend::companion::direct::origin::CompanionDevice;
use omb_backend::phone_push::{self, now_ms};
use omb_backend::phones::{self, Phones};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{Mutex, watch};

const SELF_ONLY: &str = "Only a paired phone can register its apps, and only for itself.";
/// The owner of a desktop's phones: whoever works at this machine or holds an admin session.
const OWNER: &str = "owner";
const MAX_REGISTRATION: usize = 16_384;
const MAX_OUTCOME: usize = 1_000_000;

pub(super) type Service = Arc<Phones>;

#[derive(Clone)]
struct PhoneRoutes {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    phones: Service,
}

pub(super) fn service(directory: PathBuf, mut stopping: watch::Receiver<()>) -> Service {
    let (phones, readable) = Phones::open(&directory);
    if !readable {
        eprintln!("phones: the record of paired phones could not be read; starting a new one");
    }
    tokio::spawn(phones.clone().forget_gone(phone_push::gone_keys()));
    let closing = phones.clone();
    tokio::spawn(async move {
        let _ = stopping.changed().await;
        closing.jobs().close();
    });
    phones
}

pub(super) fn router(
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    phones: Service,
) -> Router {
    Router::new()
        .route("/api/phones", any(route))
        .route("/api/phones/{*rest}", any(route))
        .with_state(PhoneRoutes {
            desktop,
            lease,
            phones,
        })
}

fn failure(status: StatusCode, error: &str) -> Response {
    (status, Json(json!({ "error": error }))).into_response()
}

fn not_found() -> Response {
    failure(StatusCode::NOT_FOUND, "not found")
}

fn session_expired() -> Response {
    failure(StatusCode::UNAUTHORIZED, "Session expired")
}

fn user_error(key: &str, error: &str) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({ "error": error, "errorKey": key })),
    )
        .into_response()
}

fn device_id(request: &Request) -> Option<String> {
    #[cfg(feature = "companion-direct")]
    return request
        .extensions()
        .get::<CompanionDevice>()
        .map(|device| device.id().to_owned());
    #[cfg(not(feature = "companion-direct"))]
    {
        let _ = request;
        None
    }
}

/// `/^application\/json\b/i`, as pinned Node tests the header.
fn json_type(headers: &HeaderMap) -> bool {
    const MIME: &[u8] = b"application/json";
    let value = headers
        .get(CONTENT_TYPE)
        .map(HeaderValue::as_bytes)
        .unwrap_or_default();
    value.len() >= MIME.len()
        && value[..MIME.len()].eq_ignore_ascii_case(MIME)
        && value
            .get(MIME.len())
            .is_none_or(|byte| !(byte.is_ascii_alphanumeric() || *byte == b'_'))
}

/// The body as pinned Node's `readBody` reads it: an empty body is `{}`.
async fn read_json(request: Request, limit: usize) -> Result<Value, Box<Response>> {
    let bytes = match tokio::time::timeout(
        std::time::Duration::from_secs(5),
        to_bytes(request.into_body(), limit),
    )
    .await
    {
        Err(_) => {
            return Err(Box::new(failure(
                StatusCode::REQUEST_TIMEOUT,
                "request body timed out",
            )));
        }
        Ok(Err(_)) => {
            return Err(Box::new(failure(
                StatusCode::PAYLOAD_TOO_LARGE,
                "body too large",
            )));
        }
        Ok(Ok(bytes)) => bytes,
    };
    if bytes.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    omb_backend::json_input::from_str(&String::from_utf8_lossy(&bytes))
        .map_err(|_| Box::new(failure(StatusCode::BAD_REQUEST, "invalid JSON body")))
}

/// `decodeURIComponent`: `None` where it would throw.
fn decode_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = bytes.get(index + 1..index + 3)?;
            if !hex.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            out.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn job_action(path: &str) -> Option<&str> {
    let (id, action) = path
        .strip_prefix("/api/phones/self/jobs/")?
        .rsplit_once('/')?;
    (!id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        && matches!(action, "lease" | "result"))
    .then_some(action)
}

/// The phone routes a `client` session may reach; every other `/api/phones` route needs `admin`.
fn client_route(method: &Method, path: &str) -> bool {
    match path {
        "/api/phones/self" => matches!(*method, Method::GET | Method::PUT | Method::DELETE),
        "/api/phones/self/jobs" => *method == Method::GET,
        _ => *method == Method::POST && job_action(path).is_some(),
    }
}

/// `sharedMembership` as far as this server can be shared: a sign-in member list in the environment or in
/// `config.json`. A config that cannot be read counts as shared, so no phone is offered.
async fn shared(state: &PhoneRoutes) -> bool {
    let named = |list: &str| {
        list.split([',', ' ', '\n', '\t', '\r'])
            .any(|part| !part.is_empty())
    };
    if std::env::var("OMB_SIGNIN_MEMBER_EMAILS").is_ok_and(|list| named(&list)) {
        return true;
    }
    let config = {
        let lease = state.lease.lock().await;
        lease
            .ensure_current()
            .and_then(|()| lease.open_root())
            .and_then(|root| provider_settings::read_config(&root))
    };
    let Ok(config) = config else {
        return true;
    };
    let config: Value = serde_json::from_slice(&config).unwrap_or(Value::Null);
    config["signIn"]["members"]
        .as_array()
        .is_some_and(|members| {
            members.iter().any(|member| match member {
                Value::Null => false,
                Value::String(list) => named(list),
                _ => true,
            })
        })
}

async fn route(
    State(state): State<PhoneRoutes>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    request: Request,
) -> Response {
    let path = request.uri().path().to_owned();
    let mut response = if path == "/api/phones/self" || path.starts_with("/api/phones/self/") {
        own_phone(&state, &headers, companion, request, &path).await
    } else {
        computer(&state, &headers, companion, request, &path).await
    };
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// A phone's own routes, keyed by what authenticated it, never by the body.
async fn own_phone(
    state: &PhoneRoutes,
    headers: &HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    request: Request,
    path: &str,
) -> Response {
    let method = request.method().clone();
    let client = client_route(&method, path);
    let grant = match workspace_grant(&state.desktop, headers, !client, companion) {
        Ok(grant) => grant,
        Err(refusal) => return *refusal,
    };
    if client
        && let ReadGrant::Session(session) = &grant
        && let Err(refusal) = session.require_client()
    {
        return *refusal;
    }
    let device = device_id(&request);
    let key = match (&grant, device.as_deref()) {
        (ReadGrant::Companion, Some(id)) => Some(format!("companion:{id}")),
        (ReadGrant::Session(session), _) => session.phone_id().map(|id| format!("session:{id}")),
        _ => None,
    };
    let owner = match &grant {
        ReadGrant::Session(_) if grant.member() => None,
        _ if shared(state).await => None,
        _ => Some(OWNER),
    };
    let (Some(key), Some(owner)) = (key, owner) else {
        return grant.response(failure(StatusCode::FORBIDDEN, SELF_ONLY));
    };
    state.phones.registry().seen(&key, now_ms());
    let answer = match (&method, path) {
        (&Method::PUT, "/api/phones/self") => {
            if !json_type(headers) {
                return failure(StatusCode::UNSUPPORTED_MEDIA_TYPE, "JSON required");
            }
            let body = match read_json(request, MAX_REGISTRATION).await {
                Ok(body) => body,
                Err(refusal) => return *refusal,
            };
            if !grant.live() {
                return session_expired();
            }
            let Some(registration) = phones::registration(&body) else {
                return failure(StatusCode::BAD_REQUEST, "Invalid phone registration");
            };
            let mut registry = state.phones.registry();
            let now = now_ms();
            match registry.register(&key, owner, registration, now) {
                Err(refusal) => failure(
                    StatusCode::from_u16(refusal.status()).unwrap_or(StatusCode::CONFLICT),
                    refusal.text(),
                ),
                Ok(()) => {
                    let mut answer = Map::new();
                    if let Some(phone) = registry
                        .list(Some(owner), now, |_| false)
                        .into_iter()
                        .find(|phone| phone["key"] == key.as_str())
                    {
                        answer.insert("phone".into(), phone);
                    }
                    Json(Value::Object(answer)).into_response()
                }
            }
        }
        (&Method::GET, "/api/phones/self") => {
            let phone = state
                .phones
                .registry()
                .list(Some(owner), now_ms(), |_| false)
                .into_iter()
                .find(|phone| phone["key"] == key.as_str())
                .unwrap_or(Value::Null);
            Json(json!({ "phone": phone })).into_response()
        }
        (&Method::DELETE, "/api/phones/self") => removal(state, &key, false),
        (&Method::GET, "/api/phones/self/jobs") => {
            if !state.phones.registry().contains(&key) {
                return grant.response(failure(StatusCode::NOT_FOUND, "Register this phone first"));
            }
            state.phones.jobs().poll(&key).await;
            if !grant.live() {
                return session_expired();
            }
            Json(json!({ "job": null })).into_response()
        }
        (&Method::POST, _) if job_action(path) == Some("lease") => {
            Json(json!({ "active": false })).into_response()
        }
        (&Method::POST, _) if job_action(path) == Some("result") => {
            if !json_type(headers) {
                return failure(StatusCode::UNSUPPORTED_MEDIA_TYPE, "JSON required");
            }
            let body = match read_json(request, MAX_OUTCOME).await {
                Ok(body) => body,
                Err(refusal) => return *refusal,
            };
            if phones::job_outcome(&body) {
                failure(StatusCode::CONFLICT, phones::EXPIRED_JOB_TEXT)
            } else {
                failure(
                    StatusCode::BAD_REQUEST,
                    "Send { ok: true, result } or { ok: false, error, code? }.",
                )
            }
        }
        _ => not_found(),
    };
    grant.response(answer)
}

fn removal(state: &PhoneRoutes, key: &str, block: bool) -> Response {
    match state.phones.remove(key, block) {
        Ok(removed) => Json(json!({ "removed": removed })).into_response(),
        Err(_) => failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save the record of paired phones",
        ),
    }
}

/// The computer's view: every paired phone, and removing one so its key stays refused until it pairs again.
async fn computer(
    state: &PhoneRoutes,
    headers: &HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    request: Request,
    path: &str,
) -> Response {
    let method = request.method().clone();
    let grant = match workspace_grant(&state.desktop, headers, true, companion) {
        Ok(grant) => grant,
        Err(refusal) => return *refusal,
    };
    let one = path
        .strip_prefix("/api/phones/")
        .filter(|key| !key.is_empty() && !key.contains('/'));
    let listing = path == "/api/phones" && method == Method::GET;
    let removing = one.is_some() && method == Method::DELETE;
    if grant.companion() {
        return if listing {
            user_error(
                "serverError.phone.list",
                "Only the owner or an admin can list phones.",
            )
        } else if removing {
            user_error(
                "serverError.phone.remove",
                "Only the owner or an admin can remove phones.",
            )
        } else {
            not_found()
        };
    }
    if removing
        && matches!(grant, ReadGrant::Owner)
        && let Err(refusal) = state.desktop.authorize_write(headers)
    {
        return crate::protocol::refusal_response(refusal);
    }
    let answer = if listing {
        let owner = if shared(state).await {
            None
        } else {
            Some(OWNER)
        };
        let phones = state.phones.registry().list(owner, now_ms(), |_| false);
        Json(json!({ "phones": phones })).into_response()
    } else if let Some(key) = one.filter(|_| removing) {
        match decode_component(key) {
            Some(key) => removal(state, &key, true),
            None => not_found(),
        }
    } else {
        not_found()
    };
    grant.response(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_content_type_as_pinned_node_does() {
        let typed = |value: &'static [u8]| {
            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_TYPE, HeaderValue::from_bytes(value).unwrap());
            json_type(&headers)
        };
        assert!(typed(b"application/json"));
        assert!(typed(b"Application/JSON; charset=utf-8"));
        assert!(typed(b"application/json-patch"));
        assert!(!typed(b"application/jsonx"));
        assert!(!typed(b"text/plain"));
        assert!(!json_type(&HeaderMap::new()));
    }

    #[test]
    fn decodes_a_key_as_decode_uri_component_does() {
        assert_eq!(
            decode_component("session%3Aabc").as_deref(),
            Some("session:abc")
        );
        assert_eq!(decode_component("a+b").as_deref(), Some("a+b"));
        assert_eq!(decode_component("%"), None);
        assert_eq!(decode_component("%+1"), None);
        assert_eq!(decode_component("%FF"), None);
        assert_eq!(decode_component("%C3%A9").as_deref(), Some("é"));
    }

    #[test]
    fn a_client_session_reaches_only_its_own_phone_routes() {
        assert!(client_route(&Method::PUT, "/api/phones/self"));
        assert!(client_route(&Method::GET, "/api/phones/self/jobs"));
        assert!(client_route(
            &Method::POST,
            "/api/phones/self/jobs/a-1_b/lease"
        ));
        assert!(client_route(
            &Method::POST,
            "/api/phones/self/jobs/a/result"
        ));
        assert!(!client_route(
            &Method::POST,
            "/api/phones/self/jobs/a/b/lease"
        ));
        assert!(!client_route(&Method::GET, "/api/phones/self/jobs/a/lease"));
        assert!(!client_route(&Method::POST, "/api/phones/self"));
        assert!(!client_route(&Method::GET, "/api/phones"));
        assert!(!client_route(&Method::DELETE, "/api/phones/session:a"));
    }
}
