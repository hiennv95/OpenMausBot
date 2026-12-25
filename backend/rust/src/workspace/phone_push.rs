use super::{CompanionRead, ReadGrant, workspace_grant};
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
use omb_backend::phone_push::{self, Access, HttpRelay, PhonePush, Registration};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

const MAX_BODY: usize = 32_768;
const MAX_PRESENCE_BODY: usize = 1_024;

type AccessFn = Box<dyn Fn() -> Option<Access> + Send + Sync>;
pub(super) type Push = Arc<PhonePush<HttpRelay<AccessFn>>>;

#[derive(Clone)]
struct PushRoutes {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    push: Push,
}

pub(super) fn service(directory: PathBuf) -> Push {
    let (state, readable) = phone_push::State::open(&directory);
    if !readable {
        eprintln!(
            "[phone-push] the saved phone registrations could not be read; phones register again when they connect"
        );
    }
    let access: AccessFn =
        Box::new(move || phone_push::access_from(&|name| std::env::var(name).ok(), &directory));
    let push = PhonePush::new(state, HttpRelay::new(access));
    tokio::spawn(push.clone().forget_gone());
    push
}

pub(super) fn router(
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    push: Push,
) -> Router {
    Router::new()
        .route("/api/push/device", any(device))
        .route("/api/push/presence", any(presence))
        .with_state(PushRoutes {
            desktop,
            lease,
            push,
        })
}

fn failure(status: StatusCode, error: &str) -> Response {
    (status, Json(json!({ "error": error }))).into_response()
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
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

/// The calling phone's key, as `phoneKey` mints it, or the refusal.
fn phone_key(
    state: &PushRoutes,
    headers: &HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    device_id: Option<&str>,
) -> Result<(ReadGrant, String), Response> {
    let grant =
        workspace_grant(&state.desktop, headers, false, companion).map_err(|refusal| *refusal)?;
    if let ReadGrant::Session(session) = &grant
        && let Err(refusal) = session.require_client()
    {
        return Err(*refusal);
    }
    let key = match (&grant, device_id) {
        (ReadGrant::Companion, Some(id)) => Some(format!("companion:{id}")),
        (ReadGrant::Session(session), _) => session.phone_id().map(|id| format!("session:{id}")),
        _ => None,
    };
    match key {
        Some(key) => Ok((grant, key)),
        None => Err(grant.response(failure(
            StatusCode::FORBIDDEN,
            super::phone_activity::SELF_ONLY,
        ))),
    }
}

fn json_content(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
}

async fn body_of(request: Request, limit: usize) -> Option<Value> {
    let bytes = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        to_bytes(request.into_body(), limit),
    )
    .await
    .ok()?
    .ok()?;
    omb_backend::json_input::from_slice::<Value>(&bytes).ok()
}

async fn enabled(state: &PushRoutes) -> std::io::Result<bool> {
    let lease = state.lease.lock().await;
    lease.ensure_current()?;
    let root = lease.open_root()?;
    let config = match std::env::var(phone_push::ENABLED_ENV).as_deref() {
        Ok("0" | "1") => Value::Null,
        _ => serde_json::from_slice(&super::provider_settings::read_config(&root)?)
            .unwrap_or(Value::Null),
    };
    Ok(phone_push::enabled(
        std::env::var(phone_push::ENABLED_ENV).ok().as_deref(),
        &config,
    ))
}

async fn device(
    State(state): State<PushRoutes>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    request: Request,
) -> Response {
    let id = device_id(&request);
    let (grant, key) = match phone_key(&state, &headers, companion, id.as_deref()) {
        Ok(found) => found,
        Err(refusal) => return no_store(refusal),
    };
    let method = request.method().clone();
    let registration = match method {
        Method::GET | Method::DELETE => None,
        Method::PUT => {
            if !json_content(&headers) {
                return no_store(failure(StatusCode::UNSUPPORTED_MEDIA_TYPE, "JSON required"));
            }
            let parsed = body_of(request, MAX_BODY)
                .await
                .as_ref()
                .and_then(Registration::parse);
            if !grant.live() {
                return no_store(grant.response(StatusCode::UNAUTHORIZED.into_response()));
            }
            match parsed {
                Some(registration) => Some(registration),
                None => {
                    return no_store(failure(
                        StatusCode::BAD_REQUEST,
                        "Invalid push registration",
                    ));
                }
            }
        }
        _ => {
            return no_store(failure(
                StatusCode::METHOD_NOT_ALLOWED,
                "Method not allowed",
            ));
        }
    };
    let Ok(enabled) = enabled(&state).await else {
        return no_store(failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "Push could not be read",
        ));
    };
    let answer = match (method, registration) {
        (Method::DELETE, _) => match state.push.remove(&key).await {
            Ok(_) => Json(state.push.answer(&key, enabled)).into_response(),
            Err(_) => failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not save the registration",
            ),
        },
        (_, Some(registration)) => match state.push.register(&key, &registration, enabled).await {
            Ok(Ok(answer)) => Json(answer).into_response(),
            Ok(Err(full)) => failure(StatusCode::CONFLICT, &full.to_string()),
            Err(_) => failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not save the registration",
            ),
        },
        _ => Json(state.push.answer(&key, enabled)).into_response(),
    };
    no_store(grant.response(answer))
}

async fn presence(
    State(state): State<PushRoutes>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    request: Request,
) -> Response {
    let id = device_id(&request);
    let (grant, _key) = match phone_key(&state, &headers, companion, id.as_deref()) {
        Ok(found) => found,
        Err(refusal) => return no_store(refusal),
    };
    if request.method() != Method::PUT {
        return no_store(failure(
            StatusCode::METHOD_NOT_ALLOWED,
            "Method not allowed",
        ));
    }
    if !json_content(&headers) {
        return no_store(failure(StatusCode::UNSUPPORTED_MEDIA_TYPE, "JSON required"));
    }
    let body = body_of(request, MAX_PRESENCE_BODY).await;
    if !grant.live() {
        return no_store(grant.response(StatusCode::UNAUTHORIZED.into_response()));
    }
    let away = body
        .as_ref()
        .and_then(Value::as_object)
        .filter(|object| object.len() == 1)
        .and_then(|object| object.get("away"))
        .and_then(Value::as_bool);
    match away {
        Some(away) => no_store(grant.response(Json(json!({ "away": away })).into_response())),
        None => no_store(failure(StatusCode::BAD_REQUEST, "Invalid presence")),
    }
}
