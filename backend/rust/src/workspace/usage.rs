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

/// The settings file, an empty record where there is none, and an error where it is not a settings file.
fn stored_config(data_dir: &Path) -> io::Result<Value> {
    let bytes = match std::fs::read(data_dir.join("config.json")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(json!({})),
        Err(error) => return Err(error),
    };
    let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let config: Value = serde_json::from_slice(text)?;
    if config.is_object() {
        Ok(config)
    } else {
        Err(io::ErrorKind::InvalidData.into())
    }
}

fn save_caps(data_dir: &Path, caps: Value) -> io::Result<()> {
    let mut config = stored_config(data_dir)?;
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
        saved: saved_caps(&stored_config(&data_dir).unwrap_or(Value::Null)),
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
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "error": "The settings file was left as it is because it could not be read or written, so nothing was saved." }),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_settings_file_that_cannot_be_read_is_left_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let caps = json!({ "stops": "nothing" });
        save_caps(dir.path(), caps.clone()).unwrap();
        for damaged in [
            &b"{\"groq\":{\"key\":\"kept\"},}"[..],
            b"[]",
            b"",
            b"{\"a\":\"\xff\"}x",
        ] {
            std::fs::write(&path, damaged).unwrap();
            assert!(save_caps(dir.path(), caps.clone()).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), damaged);
        }
        std::fs::write(&path, b"\xef\xbb\xbf{\"language\":\"vi\"}").unwrap();
        save_caps(dir.path(), caps.clone()).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&std::fs::read(&path).unwrap()).unwrap(),
            json!({ "language": "vi", "usageCaps": caps })
        );
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(save_caps(dir.path(), caps).is_err());
        assert!(path.is_dir());
    }
}
