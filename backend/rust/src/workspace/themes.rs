use super::Workspace;
use crate::desktop::Desktop;
use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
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
        Err(response) => return response,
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

async fn read_body(body: Body, limit: usize) -> Result<Value, Response> {
    let bytes = to_bytes(body, limit).await.map_err(|_| {
        no_store(
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({ "error": "Request body too large" }),
        )
    })?;
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    omb_backend::json_input::from_slice(&bytes).map_err(|_| {
        no_store(
            StatusCode::BAD_REQUEST,
            json!({ "error": "invalid JSON body" }),
        )
    })
}
