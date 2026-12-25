use super::{CompanionRead, ReadGrant, folder, workspace_grant};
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
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::fs::File;
use std::io;
use std::sync::Arc;
use tokio::sync::Mutex;

const PATH: &str = "/api/push/activity";
const STORE: &str = "push-activity.json";
const MAX_STORE: usize = 4 * 1024 * 1024;
const MAX_BODY: usize = 32_768;
const MAX_PHONES: usize = 50;

#[derive(Clone)]
struct ActivityRead {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
}

pub(super) fn router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    Router::new()
        .route(PATH, any(activity))
        .with_state(ActivityRead { desktop, lease })
}

async fn activity(
    State(state): State<ActivityRead>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    request: Request,
) -> Response {
    #[cfg(feature = "companion-direct")]
    let device_id = request
        .extensions()
        .get::<CompanionDevice>()
        .map(|device| device.id().to_owned());
    #[cfg(not(feature = "companion-direct"))]
    let device_id: Option<String> = None;
    let mut response = as_phone(state, headers, companion, device_id.as_deref(), request).await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn as_phone(
    state: ActivityRead,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    device_id: Option<&str>,
    request: Request,
) -> Response {
    let grant = match workspace_grant(&state.desktop, &headers, false, companion) {
        Ok(grant) => grant,
        Err(refusal) => return *refusal,
    };
    if let ReadGrant::Session(session) = &grant
        && let Err(refusal) = session.require_client()
    {
        return *refusal;
    }
    let key = match (&grant, device_id) {
        (ReadGrant::Companion, Some(id)) => Some(format!("companion:{id}")),
        (ReadGrant::Session(session), _) => session.phone_id().map(|id| format!("session:{id}")),
        _ => None,
    };
    let Some(key) = key else {
        return grant.response(
            (StatusCode::FORBIDDEN, Json(json!({ "error": SELF_ONLY }))).into_response(),
        );
    };
    let method = request.method().clone();
    let registration = match method {
        Method::GET | Method::DELETE => None,
        Method::PUT => {
            if !headers
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| {
                    value
                        .split(';')
                        .next()
                        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
                })
            {
                return failure(StatusCode::UNSUPPORTED_MEDIA_TYPE, "JSON required");
            }
            let Ok(Ok(bytes)) = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                to_bytes(request.into_body(), MAX_BODY),
            )
            .await
            else {
                return failure(StatusCode::BAD_REQUEST, "Invalid activity registration");
            };
            let Ok(mut input) = omb_backend::json_input::from_slice::<Value>(&bytes) else {
                return failure(StatusCode::BAD_REQUEST, "Invalid activity registration");
            };
            if !activity_valid(&input) {
                return failure(StatusCode::BAD_REQUEST, "Invalid activity registration");
            }
            normalize_tokens(&mut input);
            Some(input)
        }
        _ => return failure(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed"),
    };
    let lease = state.lease.lock().await;
    if !grant.live() {
        return grant.response(StatusCode::UNAUTHORIZED.into_response());
    }
    grant.response(
        match lease
            .ensure_current()
            .and_then(|()| lease.open_root())
            .and_then(|root| answer(&root, &key, method == Method::DELETE, registration))
        {
            Ok(Some(answer)) => Json(answer).into_response(),
            Ok(None) => failure(StatusCode::CONFLICT, "Too many phones"),
            Err(_) if method == Method::GET => failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "Push activity could not be read",
            ),
            Err(_) => failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not save the registration",
            ),
        },
    )
}

fn failure(status: StatusCode, error: &str) -> Response {
    (status, Json(json!({ "error": error }))).into_response()
}

fn normalize_tokens(registration: &mut Value) {
    fn normalize(value: &mut Value) {
        if let Some(token) = value.as_str() {
            *value = Value::String(token.trim().to_ascii_lowercase());
        }
    }
    if let Some(token) = registration.get_mut("startToken") {
        normalize(token);
    }
    if let Some(activities) = registration
        .get_mut("activities")
        .and_then(Value::as_array_mut)
    {
        for activity in activities {
            normalize(&mut activity["token"]);
        }
    }
}

fn read_optional(root: &File, name: &str, limit: usize) -> io::Result<Value> {
    match folder::read(root, name, limit) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Value::Null),
        Err(error) => Err(error),
    }
}

fn answer(
    root: &File,
    key: &str,
    remove: bool,
    registration: Option<Value>,
) -> io::Result<Option<Value>> {
    let enabled = match std::env::var("OMB_PHONE_PUSH").as_deref() {
        Ok("0") => false,
        Ok("1") => true,
        _ => {
            let config = super::provider_settings::read_config(root)?;
            let config: Value = serde_json::from_slice(&config).unwrap_or(Value::Null);
            config["features"]["phonePush"] != false
        }
    };
    let store = read_optional(root, STORE, MAX_STORE)?;
    let registration = registration.filter(|_| enabled);
    let mut phones: Cow<'_, [Value]> = match saved_phones(&store) {
        Some(phones) => Cow::Borrowed(phones),
        None if store.is_null() || (!remove && registration.is_none()) => Cow::Borrowed(&[]),
        None => return Err(io::ErrorKind::InvalidData.into()),
    };
    if remove || registration.is_some() {
        let phones = phones.to_mut();
        let before = phones.len();
        phones.retain(|phone| phone["key"] != key);
        if let Some(registration) = registration {
            if phones.len() >= MAX_PHONES {
                return Ok(None);
            }
            phones.push(json!({
                "key": key,
                "registration": registration,
                "updatedAt": super::now_ms()?,
            }));
        } else if phones.len() == before {
            return Ok(Some(
                json!({ "push": push_state(root, enabled), "activity": null }),
            ));
        }
        let bytes = serde_json::to_vec(&json!({ "version": 1, "phones": phones }))?;
        if bytes.len() > MAX_STORE {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        folder::write_private_atomic(root, STORE, ".push-activity-", &bytes)?;
        root.sync_all()?;
    }
    let push = push_state(root, enabled);
    let activity = phones
        .iter()
        .find(|phone| phone["key"] == key)
        .map(|phone| activity_summary(&phone["registration"]));
    Ok(Some(json!({ "push": push, "activity": activity })))
}

fn push_state(root: &File, enabled: bool) -> &'static str {
    const MAX_TUNNEL_FILE: usize = 64 * 1024;
    let tunnel = folder::read(root, omb_backend::phone_push::TUNNEL_FILE, MAX_TUNNEL_FILE).ok();
    if !enabled {
        "off"
    } else if omb_backend::phone_push::access(&|name| std::env::var(name).ok(), tunnel.as_deref())
        .is_none()
    {
        "no-account"
    } else {
        "on"
    }
}

fn valid_key(key: &str) -> bool {
    key.split_once(':').is_some_and(|(scheme, id)| {
        matches!(scheme, "companion" | "session")
            && (1..=128).contains(&id.len())
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    })
}

fn saved_phones(store: &Value) -> Option<&[Value]> {
    let phones = store["phones"].as_array()?;
    if store["version"] != 1
        || phones.len() > MAX_PHONES
        || !phones.iter().all(|row| {
            row["key"].as_str().is_some_and(valid_key)
                && row["updatedAt"].is_number()
                && activity_valid(&row["registration"])
        })
    {
        return None;
    }
    Some(phones.as_slice())
}

pub(super) const SELF_ONLY: &str =
    "Only a paired phone can register for alerts, and only for itself.";

fn push_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 120
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

pub(super) fn activity_summary(registration: &Value) -> Value {
    let headlines = registration.get("headlines").cloned().unwrap_or(json!({}));
    let needs_you = headlines
        .get("needsYou")
        .and_then(Value::as_str)
        .unwrap_or("");
    let working = headlines
        .get("working")
        .and_then(Value::as_str)
        .unwrap_or("");
    let ongoing = registration
        .get("ongoing")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let kinds = registration
        .get("kinds")
        .cloned()
        .unwrap_or(json!(["needsYou", "working"]));
    let activities = registration
        .get("activities")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("botId").cloned())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let can_start = registration
        .get("startToken")
        .and_then(Value::as_str)
        .is_some();
    json!({
        "scheme": registration.get("scheme").cloned().unwrap_or(Value::Null),
        "headlines": { "needsYou": needs_you, "working": working },
        "ongoing": ongoing,
        "kinds": kinds,
        "activities": activities,
        "canStart": can_start,
    })
}

fn no_control(value: &str) -> bool {
    !value
        .chars()
        .any(|char| char.is_control() || char == '\u{2028}' || char == '\u{2029}')
}

fn headline_valid(value: &Value) -> bool {
    let Some(text) = value.as_str() else {
        return false;
    };
    let chars = text.encode_utf16().count();
    (1..=120).contains(&chars) && text.contains("{name}") && no_control(text)
}

fn apns_token(value: &Value) -> bool {
    let Some(token) = value.as_str() else {
        return false;
    };
    let token = token.trim().to_lowercase();
    (64..=200).contains(&token.len()) && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn status_valid(value: &Value) -> bool {
    let Some(text) = value.as_str() else {
        return false;
    };
    if text.trim() != text {
        return false;
    }
    let chars = text.encode_utf16().count();
    (1..=80).contains(&chars) && no_control(text)
}

fn visual_valid(value: &Value) -> bool {
    let Some(visual) = value.as_object() else {
        return false;
    };
    if visual.len() != 3 {
        return false;
    }
    let hex = |value: Option<&Value>| {
        value.and_then(Value::as_str).is_some_and(|color| {
            color.len() == 7
                && color.as_bytes()[0] == b'#'
                && color[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    };
    if !hex(visual.get("color")) {
        return false;
    }
    let Some(gradient) = visual.get("gradient").and_then(Value::as_array) else {
        return false;
    };
    if gradient.is_empty() || gradient.len() > 4 || !gradient.iter().all(|color| hex(Some(color))) {
        return false;
    }
    visual
        .get("body")
        .and_then(Value::as_str)
        .is_some_and(|body| {
            let mut chars = body.chars();
            matches!(chars.next(), Some('a'..='z'))
                && body.len() <= 40
                && body
                    .bytes()
                    .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
        })
}

pub(super) fn activity_valid(body: &Value) -> bool {
    let Some(object) = body.as_object() else {
        return false;
    };
    if !object.keys().all(|key| {
        matches!(
            key.as_str(),
            "scheme"
                | "headlines"
                | "startToken"
                | "activities"
                | "visuals"
                | "fallbackVisual"
                | "ongoing"
                | "kinds"
                | "statuses"
        )
    }) {
        return false;
    }
    if !object
        .get("scheme")
        .and_then(Value::as_str)
        .is_some_and(|scheme| {
            matches!(
                scheme,
                "openmausbot" | "openmausbot-dev" | "openmausbot-next"
            )
        })
    {
        return false;
    }
    let Some(headlines) = object.get("headlines").and_then(Value::as_object) else {
        return false;
    };
    if headlines.len() != 2
        || !headline_valid(headlines.get("needsYou").unwrap_or(&Value::Null))
        || !headline_valid(headlines.get("working").unwrap_or(&Value::Null))
    {
        return false;
    }
    if let Some(token) = object.get("startToken")
        && !apns_token(token)
    {
        return false;
    }
    if let Some(activities) = object.get("activities") {
        let Some(items) = activities.as_array() else {
            return false;
        };
        if items.len() > 10
            || !items.iter().all(|item| {
                item.as_object().is_some_and(|item| {
                    item.len() == 2
                        && item
                            .get("botId")
                            .and_then(Value::as_str)
                            .is_some_and(push_id)
                        && apns_token(item.get("token").unwrap_or(&Value::Null))
                })
            })
        {
            return false;
        }
    }
    if let Some(visuals) = object.get("visuals") {
        let Some(visuals) = visuals.as_object() else {
            return false;
        };
        if visuals.len() > 60
            || !visuals
                .iter()
                .all(|(id, visual)| push_id(id) && visual_valid(visual))
        {
            return false;
        }
    }
    if let Some(fallback) = object.get("fallbackVisual")
        && !visual_valid(fallback)
    {
        return false;
    }
    if let Some(ongoing) = object.get("ongoing")
        && !ongoing.is_boolean()
    {
        return false;
    }
    if let Some(kinds) = object.get("kinds") {
        let Some(kinds) = kinds.as_array() else {
            return false;
        };
        if kinds.len() > 2
            || !kinds.iter().all(|kind| {
                kind.as_str()
                    .is_some_and(|kind| matches!(kind, "needsYou" | "working"))
            })
        {
            return false;
        }
    }
    if let Some(statuses) = object.get("statuses") {
        let Some(statuses) = statuses.as_object() else {
            return false;
        };
        if statuses.len() != 2 || !status_valid(statuses.get("working").unwrap_or(&Value::Null)) {
            return false;
        }
        let Some(needs) = statuses.get("needsYou").and_then(Value::as_object) else {
            return false;
        };
        if needs.len() != 4
            || ["approval", "question", "signIn", "other"]
                .iter()
                .any(|key| !status_valid(needs.get(*key).unwrap_or(&Value::Null)))
        {
            return false;
        }
    }
    true
}
