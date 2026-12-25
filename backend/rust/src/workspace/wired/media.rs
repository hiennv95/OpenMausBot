use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use omb_backend::settings_status::{
    any_media_key, custom_image_url, image_provider_key, video_provider,
};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::gate::{Gate, Rule, Scope, gate};

mod voice;
use crate::desktop::Desktop;
use crate::workspace::provider_settings::read_config;

const IMAGE_PROVIDERS: [&str; 7] = [
    "openai",
    "xai",
    "gemini",
    "openrouter",
    "modelgo",
    "higgsfield",
    "custom",
];
const VIDEO_PROVIDERS: [&str; 4] = ["openrouter", "gemini", "xai", "modelgo"];
const TEST_BODY_MAX: usize = 8192;

#[derive(Clone)]
struct Media {
    lease: Arc<Mutex<WorkspaceLease>>,
}

/// Pinned Node's `requiredScope`: only the voice list, `prepare` and `speak` are open to a chat-only session.
fn rule(method: &Method, path: &str) -> (Scope, bool) {
    let chat = matches!(
        (method.as_str(), path),
        ("GET", "/api/tts/voices") | ("POST", "/api/tts/prepare" | "/api/tts/speak")
    );
    // Companion lets a paired phone reach the voice list and voice memos too; this backend answers those 501 for now.
    let phone = matches!(
        (method.as_str(), path),
        ("POST", "/api/tts/prepare" | "/api/tts/speak")
    );
    (if chat { Scope::Client } else { Scope::Admin }, phone)
}

/// The settings routes of pictures, clips and voices. A catalogue or key check Node can only ask at a fixed official address
/// is refused with 501 before any network use.
pub(crate) fn media_router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    let rule: Rule = rule;
    Router::new()
        .route("/api/media/models", any(serve))
        .route("/api/images/{*rest}", any(serve))
        .route("/api/videos/{*rest}", any(serve))
        .route("/api/tts/{*rest}", any(serve))
        .with_state(Media { lease })
        .layer(axum::middleware::from_fn_with_state(
            Gate { desktop, rule },
            gate,
        ))
}

fn answer(status: StatusCode, body: Value) -> Response {
    (
        status,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        Json(body),
    )
        .into_response()
}

fn error(status: StatusCode, text: &str) -> Response {
    answer(status, json!({ "error": text }))
}

fn not_served(what: &str) -> Response {
    error(
        StatusCode::NOT_IMPLEMENTED,
        &format!(
            "This backend does not support {what} yet: pinned Node asks an official address that is never contacted here"
        ),
    )
}

async fn config(media: &Media) -> Option<Value> {
    let lease = media.lease.lock().await;
    let root = lease
        .ensure_current()
        .and_then(|()| lease.open_root())
        .ok()?;
    let bytes = read_config(&root).ok()?;
    if bytes.is_empty() {
        return Some(json!({}));
    }
    Some(
        omb_backend::json_input::from_slice::<Value>(&bytes)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({})),
    )
}

/// Node's `readBody(req, limit)`: an empty body is `{}`.
async fn body_json(body: Body, limit: usize) -> Result<Value, Box<Response>> {
    let bytes = to_bytes(body, limit + 1)
        .await
        .ok()
        .filter(|bytes| bytes.len() <= limit)
        .ok_or_else(|| Box::new(error(StatusCode::PAYLOAD_TOO_LARGE, "body too large")))?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    omb_backend::json_input::from_str::<Value>(&String::from_utf8_lossy(&bytes))
        .map_err(|_| Box::new(error(StatusCode::BAD_REQUEST, "invalid JSON body")))
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

async fn serve(State(media): State<Media>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let (method, path) = (parts.method, parts.uri.path().to_owned());
    let no_route = || error(StatusCode::NOT_FOUND, &format!("no route: {method} {path}"));
    let reading = method == Method::GET;
    let posting = method == Method::POST;
    if path.starts_with("/api/tts/") {
        return voice::serve(&media, &method, &path, body).await;
    }
    let route = match path.as_str() {
        "/api/media/models" if reading => "models",
        "/api/images/openrouter-models" | "/api/images/modelgo-models" | "/api/videos/models"
            if reading =>
        {
            return not_served("this model catalogue");
        }
        "/api/images/test" if posting => "images",
        "/api/videos/test" if posting => "videos",
        _ => return no_route(),
    };
    let asked = if route == "models" {
        Value::Null
    } else {
        match body_json(body, TEST_BODY_MAX).await {
            Ok(asked) => asked,
            Err(response) => return *response,
        }
    };
    let Some(config) = config(&media).await else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Settings could not be read",
        );
    };
    match route {
        "models" if any_media_key(&config, &env) => not_served("model lists for connected keys"),
        "models" => answer(StatusCode::OK, json!({ "images": [], "videos": [] })),
        "images" => image_test(&config, &asked),
        _ => video_test(&config, &asked),
    }
}

fn image_test(config: &Value, asked: &Value) -> Response {
    let Some(provider) = asked["provider"]
        .as_str()
        .filter(|provider| IMAGE_PROVIDERS.contains(provider))
    else {
        return error(
            StatusCode::BAD_REQUEST,
            &format!("provider must be one of {}", IMAGE_PROVIDERS.join(", ")),
        );
    };
    if provider == "higgsfield" {
        return not_served("the Higgsfield check");
    }
    if provider == "custom" && custom_image_url(config).is_empty() {
        return answer(StatusCode::OK, json!({ "ok": false, "reason": "no_url" }));
    }
    if image_provider_key(config, &env, provider).is_none() {
        return answer(StatusCode::OK, json!({ "ok": false, "reason": "no_key" }));
    }
    not_served("the key check")
}

fn video_test(config: &Value, asked: &Value) -> Response {
    let chosen = match asked {
        Value::Null => None,
        Value::Object(fields) => match fields.get("provider") {
            None => None,
            Some(Value::String(provider)) if VIDEO_PROVIDERS.contains(&provider.as_str()) => {
                Some(provider.as_str())
            }
            Some(_) => {
                return error(
                    StatusCode::BAD_REQUEST,
                    &format!("provider must be one of {}", VIDEO_PROVIDERS.join(", ")),
                );
            }
        },
        _ => {
            return error(
                StatusCode::BAD_REQUEST,
                &format!("provider must be one of {}", VIDEO_PROVIDERS.join(", ")),
            );
        }
    };
    let (_, ready) = video_provider(config, &env, chosen);
    if !ready {
        return answer(StatusCode::OK, json!({ "ok": false, "reason": "no_key" }));
    }
    not_served("the key check")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admin_only(method: &str, path: &str) -> bool {
        let (scope, phone) = rule(&Method::from_bytes(method.as_bytes()).unwrap(), path);
        matches!(scope, Scope::Admin) && !phone
    }

    #[test]
    fn only_the_three_voice_routes_are_open_to_a_chat_session() {
        for (method, path) in [
            ("GET", "/api/media/models"),
            ("POST", "/api/images/test"),
            ("POST", "/api/videos/test"),
            ("GET", "/api/images/openrouter-models"),
            ("GET", "/api/images/modelgo-models"),
            ("GET", "/api/videos/models"),
            ("POST", "/api/tts/voices"),
            ("GET", "/api/tts/speak"),
            ("PUT", "/api/tts/prepare"),
            ("POST", "/api/tts/transcribe"),
        ] {
            assert!(admin_only(method, path), "{method} {path}");
        }
        for (method, path) in [
            ("GET", "/api/tts/voices"),
            ("POST", "/api/tts/prepare"),
            ("POST", "/api/tts/speak"),
        ] {
            let (scope, phone) = rule(&Method::from_bytes(method.as_bytes()).unwrap(), path);
            assert!(matches!(scope, Scope::Client), "{method} {path}");
            // Companion lets a paired phone reach the voice list too; this backend answers it 501, so its phone flag waits.
            assert_eq!(phone, path != "/api/tts/voices", "{method} {path}");
        }
    }
}
