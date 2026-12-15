use super::{CompanionRead, ReadGrant, folder, workspace_grant};
use crate::desktop::Desktop;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use omb_backend::engine::provider_fleet::{ProviderFleet, provider_fleet};
use omb_backend::engine::provider_view::{describe_instances, member_instances};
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
    hidden_routes()
        .route("/api/instances", get(instances))
        .with_state(Settings { desktop, lease })
}

#[cfg(feature = "contract-fixture")]
pub(super) fn hidden_router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    hidden_routes().with_state(Settings { desktop, lease })
}

fn hidden_routes() -> Router<Settings> {
    Router::new().route("/api/instances/hidden", get(hidden))
}

async fn instances(
    State(settings): State<Settings>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    method: Method,
) -> Response {
    let grant = match workspace_grant(&settings.desktop, &headers, false, companion) {
        Ok(grant) => grant,
        Err(refusal) => return *refusal,
    };
    if method != Method::GET {
        return grant.response(
            (
                StatusCode::NOT_FOUND,
                Json(json!({"error": format!("no route: {method} /api/instances")})),
            )
                .into_response(),
        );
    }
    let claude_sign_in = if matches!(grant, ReadGrant::Owner)
        && settings.desktop.authorize_write(&headers).is_ok()
        && !matches!(
            std::env::var("OMB_CLOUD_ROLE").as_deref(),
            Ok("home" | "team")
        )
        && std::env::var("OMB_CLAUDE_SIGN_IN").as_deref() != Ok("in-app")
    {
        "terminal"
    } else {
        "in-app"
    };
    let catalog = {
        let lease = settings.lease.lock().await;
        lease
            .ensure_current()
            .and_then(|()| lease.open_root())
            .and_then(|root| {
                let fleet = provider_fleet(&read_config(&root)?)?;
                Ok(describe_instances(&root, &fleet))
            })
    };
    let response = match catalog {
        Ok(instances) => {
            let instances = if grant.member() {
                member_instances(&instances)
            } else {
                instances
            };
            Json(json!({ "instances": instances, "claudeSignIn": claude_sign_in })).into_response()
        }
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "Provider settings could not be read"})),
        )
            .into_response(),
    };
    grant.response(response)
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
