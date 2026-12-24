use super::Workspace;
use crate::desktop::Desktop;
use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use omb_backend::themes::{Themes, body_limit, handle};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::Mutex;

/// On a workspace of its own the owner is the only person with themes, as on pinned Node.
const PERSON: &str = "owner";

#[derive(Clone)]
struct ThemeRoutes {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    workspace: Option<Arc<Workspace>>,
}

pub(super) fn router(
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    workspace: Option<Arc<Workspace>>,
) -> Router {
    let state = ThemeRoutes {
        desktop,
        lease,
        workspace,
    };
    Router::new()
        .route("/api/themes", any(answer))
        .route("/api/themes/{*rest}", any(answer))
        .route("/api/theme-assets/{id}/{name}", get(asset))
        .with_state(state)
}

fn no_store(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

async fn answer(State(routes): State<ThemeRoutes>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let reading = matches!(parts.method, Method::GET | Method::HEAD);
    let allowed = if reading {
        routes.desktop.authorize_read(&parts.headers).map(|_| ())
    } else {
        routes.desktop.authorize_write(&parts.headers)
    };
    if let Err(refusal) = allowed {
        return crate::protocol::refusal_response(refusal);
    }
    let path = parts.uri.path().to_owned();
    let method = parts.method.as_str().to_owned();
    let body = match read_body(body, body_limit(&method, &path)).await {
        Ok(body) => body,
        Err((status, error)) => return no_store(status, json!({ "error": error })),
    };
    let lease = routes.lease.lock().await;
    if lease.ensure_current().is_err() {
        return no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "error": "Themes could not be read" }),
        );
    }
    let themes = Themes::new(lease.directory(), PERSON);
    let reply = match handle(&themes, &method, &path, &body) {
        Ok(reply) => reply,
        Err(_) => {
            return no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({ "error": "Themes could not be saved" }),
            );
        }
    };
    drop(lease);
    if let (Some(skin), Some(workspace)) = (reply.changed, &routes.workspace) {
        let mut frame = json!({});
        if let Some(skin) = skin {
            frame["skin"] = json!(skin);
        }
        let mut state = workspace.state.lock().expect("workspace lock");
        workspace.publish_frame(&mut state, "theme", frame);
    }
    no_store(
        StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        reply.body,
    )
}

async fn read_body(body: Body, limit: usize) -> Result<Value, (StatusCode, &'static str)> {
    let bytes = to_bytes(body, limit)
        .await
        .map_err(|_| (StatusCode::PAYLOAD_TOO_LARGE, "Request body too large"))?;
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    omb_backend::json_input::from_slice(&bytes)
        .map_err(|_| (StatusCode::BAD_REQUEST, "invalid JSON body"))
}

static ASSET_PATH: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"^/api/theme-assets/([a-z0-9][a-z0-9-]{0,47})/([a-z0-9][a-z0-9._-]{0,99})$")
        .expect("asset path")
});

async fn asset(State(routes): State<ThemeRoutes>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let Some(found) = ASSET_PATH.captures(parts.uri.path()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Err(refusal) = routes.desktop.authorize_read(&parts.headers) {
        return crate::protocol::refusal_response(refusal);
    }
    let file = {
        let lease = routes.lease.lock().await;
        if lease.ensure_current().is_err() {
            return no_store(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({ "error": "Themes could not be read" }),
            );
        }
        Themes::new(lease.directory(), PERSON).asset(&found[1], &found[2])
    };
    let Some((path, kind, bytes, modified)) = file else {
        return no_store(
            StatusCode::NOT_FOUND,
            json!({ "error": "No such theme file." }),
        );
    };
    let etag = format!(
        "\"{}-{}\"",
        omb_backend::themes::base36(bytes),
        omb_backend::themes::base36(modified.floor() as u64)
    );
    // Security: an SVG opened on its own would run as a page of this origin; sandboxed with nothing allowed, it cannot.
    let headers = [
        (header::CONTENT_TYPE, kind.to_owned()),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        (header::CACHE_CONTROL, "private, no-cache".to_owned()),
        (header::ETAG, etag.clone()),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:; sandbox"
                .to_owned(),
        ),
        (
            header::HeaderName::from_static("cross-origin-resource-policy"),
            "same-origin".to_owned(),
        ),
    ];
    let matches = parts
        .headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        == Some(etag.as_str());
    if matches {
        return (StatusCode::NOT_MODIFIED, headers).into_response();
    }
    if parts.method == Method::HEAD {
        return (
            StatusCode::OK,
            headers,
            [(header::CONTENT_LENGTH, bytes.to_string())],
        )
            .into_response();
    }
    match tokio::fs::read(&path).await {
        Ok(body) => (StatusCode::OK, headers, body).into_response(),
        Err(_) => no_store(
            StatusCode::NOT_FOUND,
            json!({ "error": "No such theme file." }),
        ),
    }
}
