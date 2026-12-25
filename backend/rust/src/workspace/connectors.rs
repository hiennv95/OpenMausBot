//! The Apps page's reads of connected apps (pinned Node server/routes/connectors-listing.ts and the reads of
//! server/routes/connectors.ts) on a backend that keeps no Composio connection: the bundled catalog, nothing connected,
//! and the tools this computer's own Email and iCloud Calendar offer.
use crate::desktop::Desktop;
use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::Mutex;

const CATALOG: &str = include_str!("shell_reads/connectors-catalog.json");
const NATIVE_TOOLS: &str = include_str!("connectors/native-tools.json");
const MAX_CONFIG: usize = 16 * 1024 * 1024;

#[derive(Clone)]
struct Connectors {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
}

pub(super) fn router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    Router::new()
        .route("/api/connectors/catalog", get(catalog))
        .route("/api/connectors/connected", get(connected))
        .route("/api/connectors", get(connected))
        .route("/api/connectors/tools", get(tools))
        .with_state(Connectors { desktop, lease })
}

fn answer(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// `managedComposioBrokerOff`: OMB_COMPOSIO_BROKER=off reaches nothing, whatever else is set.
fn broker_off() -> bool {
    env("OMB_COMPOSIO_BROKER").is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "off" | "0" | "false" | "no"
        )
    })
}

/// Whether Node would find a Composio connection here (`connectionMode` other than "unavailable"): a project key in
/// config.json, or the managed service's address and token. This backend does not hold one.
fn composio_configured(config: &Value) -> bool {
    let key = config
        .pointer("/composio/apiKey")
        .and_then(Value::as_str)
        .is_some_and(|key| !key.trim().is_empty());
    let broker = !broker_off()
        && env("OMB_COMPOSIO_BROKER_URL").is_some_and(|url| !url.trim().is_empty())
        && env("OMB_COMPOSIO_BROKER_TOKEN").is_some_and(|token| !token.trim().is_empty());
    key || broker
}

fn unsupported() -> Response {
    answer(
        StatusCode::NOT_IMPLEMENTED,
        json!({ "error": "This backend does not keep Composio connected apps yet" }),
    )
}

/// Reads config.json through the lease; a missing or unreadable file is the empty config Node starts from.
async fn config(routes: &Connectors) -> Result<Value, Box<Response>> {
    let lease = routes.lease.lock().await;
    let unavailable = || {
        answer(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "error": "The workspace could not be read" }),
        )
    };
    lease.ensure_current().map_err(|_| unavailable())?;
    let root = lease.open_root().map_err(|_| unavailable())?;
    match super::folder::read(&root, "config.json", MAX_CONFIG) {
        Ok(bytes) => Ok(
            omb_backend::json_input::from_str::<Value>(&String::from_utf8_lossy(&bytes))
                .unwrap_or_else(|_| json!({})),
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(_) => Err(Box::new(unavailable())),
    }
}

async fn read_gate(routes: &Connectors, headers: &HeaderMap) -> Result<Value, Box<Response>> {
    routes
        .desktop
        .authorize_read(headers)
        .map_err(crate::protocol::refusal_response)?;
    let config = config(routes).await?;
    if composio_configured(&config) {
        return Err(Box::new(unsupported()));
    }
    Ok(config)
}

async fn catalog(State(routes): State<Connectors>, headers: HeaderMap) -> Response {
    if let Err(refused) = read_gate(&routes, &headers).await {
        return *refused;
    }
    let bundled: Value = serde_json::from_str(CATALOG).expect("bundled connector catalog");
    let managed_host = env("OMB_DESKTOP_PARENT").as_deref() == Some("1");
    let setup = if managed_host && !broker_off() {
        "service-unavailable"
    } else {
        "needs-setup"
    };
    answer(
        StatusCode::OK,
        json!({ "configured": false, "mode": "unavailable", "setup": setup, "source": "curated", "cards": bundled["cards"] }),
    )
}

async fn connected(State(routes): State<Connectors>, headers: HeaderMap) -> Response {
    if let Err(refused) = read_gate(&routes, &headers).await {
        return *refused;
    }
    let store = if env("OMB_CREDENTIAL_STORE").as_deref() == Some("unavailable") {
        "unavailable"
    } else {
        "ok"
    };
    answer(
        StatusCode::OK,
        json!({ "configured": false, "credentialStore": store, "services": {} }),
    )
}

async fn tools(State(routes): State<Connectors>, headers: HeaderMap) -> Response {
    if let Err(refused) = read_gate(&routes, &headers).await {
        return *refused;
    }
    let services: Value = serde_json::from_str(NATIVE_TOOLS).expect("bundled native tools");
    answer(
        StatusCode::OK,
        json!({ "configured": true, "services": services }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_key_means_composio_is_configured() {
        assert!(composio_configured(
            &json!({ "composio": { "apiKey": "ak_x" } })
        ));
        assert!(!composio_configured(
            &json!({ "composio": { "apiKey": "  " } })
        ));
        assert!(!composio_configured(&json!({})));
    }

    #[test]
    fn the_bundled_lists_parse() {
        let catalog: Value = serde_json::from_str(CATALOG).unwrap();
        assert!(
            catalog["cards"]
                .as_array()
                .is_some_and(|cards| !cards.is_empty())
        );
        let tools: Value = serde_json::from_str(NATIVE_TOOLS).unwrap();
        let names: Vec<&String> = tools.as_object().unwrap().keys().collect();
        assert_eq!(names, ["email", "icloudcalendar"]);
    }
}
