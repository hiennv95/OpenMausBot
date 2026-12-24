use super::Workspace;
use crate::desktop::Desktop;
use axum::Json;
use axum::Router;
use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use omb_backend::usage::{CAPS_BODY_LIMIT, Context, handle, saved_caps};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Mutex;

#[derive(Clone)]
struct UsageRoutes {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    workspace: Option<Arc<Workspace>>,
}

pub(super) fn router(
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    workspace: Option<Arc<Workspace>>,
) -> Router {
    Router::new()
        .route("/api/usage", get(answer))
        .route("/api/usage.csv", get(answer))
        .route("/api/usage/insights", get(answer))
        .route("/api/usage/caps", get(answer).put(answer))
        .with_state(UsageRoutes {
            desktop,
            lease,
            workspace,
        })
}

fn no_store(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn read_config(data_dir: &Path) -> Value {
    std::fs::read(data_dir.join("config.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null)
}

fn save_caps(data_dir: &Path, caps: Value) -> io::Result<()> {
    let mut config = read_config(data_dir);
    if !config.is_object() {
        config = json!({});
    }
    config["usageCaps"] = caps;
    let bytes = serde_json::to_vec_pretty(&config).map_err(io::Error::other)?;
    let mut staged = tempfile::NamedTempFile::new_in(data_dir)?;
    staged.write_all(&bytes)?;
    staged.as_file().sync_all()?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(staged.path(), std::fs::Permissions::from_mode(0o600))?;
    staged
        .persist(data_dir.join("config.json"))
        .map_err(|error| error.error)?;
    std::fs::File::open(data_dir)?.sync_all()
}

fn cap_env() -> HashMap<String, String> {
    std::env::vars()
        .filter(|(name, _)| name.starts_with("OMB_USAGE_CAP_"))
        .collect()
}

async fn answer(State(routes): State<UsageRoutes>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let allowed = if parts.method == Method::GET {
        routes.desktop.authorize_read(&parts.headers).map(|_| ())
    } else {
        routes.desktop.authorize_write(&parts.headers)
    };
    if let Err(refusal) = allowed {
        return crate::protocol::refusal_response(refusal);
    }
    let body = if parts.method == Method::PUT {
        match to_bytes(body, CAPS_BODY_LIMIT).await {
            Ok(bytes) => omb_backend::json_input::from_slice::<Value>(&bytes).ok(),
            Err(_) => None,
        }
    } else {
        None
    };
    let query: Vec<(String, String)> =
        url::form_urlencoded::parse(parts.uri.query().unwrap_or("").as_bytes())
            .into_owned()
            .collect();
    let lease = routes.lease.lock().await;
    if lease.ensure_current().is_err() {
        return no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "error": "Usage could not be read" }),
        );
    }
    let data_dir = lease.directory().to_path_buf();
    let env = cap_env();
    let workspace = routes.workspace.clone();
    let bot_exists = move |id: &str| workspace.as_ref().is_some_and(|w| w.has_bot(id));
    let context = Context {
        data_dir: &data_dir,
        saved: saved_caps(&read_config(&data_dir)),
        env: &env,
        now: jiff::Timestamp::now().as_millisecond(),
        bot_exists: &bot_exists,
    };
    let reply = handle(
        &context,
        parts.method.as_str(),
        parts.uri.path(),
        &query,
        body.as_ref(),
    );
    if let Some(caps) = reply.caps
        && save_caps(&data_dir, caps).is_err()
    {
        return no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": "The usage caps could not be saved" }),
        );
    }
    drop(lease);
    let status = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    match reply.csv {
        Some((disposition, text)) => (
            status,
            [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_owned()),
                (header::CONTENT_DISPOSITION, disposition),
                (header::CACHE_CONTROL, "no-store".to_owned()),
            ],
            text,
        )
            .into_response(),
        None => no_store(status, reply.body),
    }
}
