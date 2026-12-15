use super::{CompanionRead, folder, workspace_grant};
use crate::desktop::Desktop;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use omb_backend::engine::provider_fleet::{ProviderFleet, provider_fleet};
use omb_backend::workspace_lease::WorkspaceLease;
use serde::Serialize;
use serde_json::json;
use std::fs::File;
use std::io;
use std::sync::Arc;
use tokio::sync::Mutex;

const MAX_CONFIG_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone)]
struct Settings {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
}

pub(super) fn router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    Router::new()
        .route("/api/instances/hidden", get(hidden))
        .with_state(Settings { desktop, lease })
}

async fn hidden(
    State(settings): State<Settings>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    method: Method,
) -> Response {
    let grant = match workspace_grant(&settings.desktop, &headers, true, companion) {
        Ok(grant) => grant,
        Err(refusal) => return *refusal,
    };
    if method != Method::GET {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": format!("no route: {method} /api/instances/hidden")})),
        )
            .into_response();
    }
    let instances = {
        let lease = settings.lease.lock().await;
        lease
            .ensure_current()
            .and_then(|()| lease.open_root())
            .and_then(|root| load(&root))
    };
    grant.response(match instances {
        Ok(instances) => Json(json!({ "instances": instances })).into_response(),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "Provider settings could not be read"})),
        )
            .into_response(),
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HiddenInstance {
    instance_id: String,
    driver_kind: String,
    display_name: String,
}

fn load(directory: &File) -> io::Result<Vec<HiddenInstance>> {
    let bytes = read_config(directory)?;
    Ok(provider_fleet(&bytes)
        .map(|fleet| fleet.instances)
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| entry.hidden)
        .map(|entry| HiddenInstance {
            instance_id: entry.id,
            driver_kind: entry.driver,
            display_name: entry.display_name,
        })
        .collect())
}

fn read_config(directory: &File) -> io::Result<Vec<u8>> {
    let mut bytes = match folder::read(directory, "config.json", MAX_CONFIG_BYTES) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    if bytes.starts_with(b"\xef\xbb\xbf") {
        bytes.drain(..3);
    }
    Ok(bytes)
}

pub(super) fn has_native_codex(directory: &File) -> bool {
    read_config(directory)
        .ok()
        .and_then(|bytes| provider_fleet(&bytes).ok())
        .as_ref()
        .is_some_and(ProviderFleet::allows_anonymous_codex_catalog)
}
