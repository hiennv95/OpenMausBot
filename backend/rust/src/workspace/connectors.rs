//! The Apps page's connected apps (pinned Node server/routes/connectors-listing.ts, composio-users.ts and
//! connectors.ts) on a backend that keeps no Composio connection: the bundled catalog, nothing connected, the tools
//! this computer's own Email and iCloud Calendar offer, and Node's own refusals for connecting and disconnecting.
use super::CompanionRead;
use super::admin_caller::{Caller, admitted};
use crate::desktop::Desktop;
use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::Mutex;

const CATALOG: &str = include_str!("shell_reads/connectors-catalog.json");
const NATIVE_TOOLS: &str = include_str!("connectors/native-tools.json");
const MAX_CONFIG: usize = 16 * 1024 * 1024;
const BODY_MAX: usize = 1_000_000;
const ALIAS_MAX: usize = 64;
const NO_SERVICE: &str = "The connected-apps service is unavailable";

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
        .route("/api/connectors/composio-users", any(users))
        .route("/api/connectors/composio-users/{action}", any(users))
        .route("/api/connectors/{slug}", any(change))
        .route("/api/connectors/{slug}/{*rest}", any(change))
        .with_state(Connectors { desktop, lease })
}

fn answer(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// `managedComposioBrokerOff`: OMB_COMPOSIO_BROKER=off reaches nothing, whatever else is set.
pub(super) fn broker_off() -> bool {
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

/// Admits the caller and answers as Node does where nothing is connected; 501 where Node would find a connection.
async fn without_connection(
    routes: &Connectors,
    headers: &HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    method: &Method,
    respond: impl AsyncFnOnce(&Value) -> Response,
) -> Response {
    let caller: Caller = match admitted(&routes.desktop, headers, &companion, method) {
        Ok(caller) => caller,
        Err(refused) => return *refused,
    };
    let answered = match config(routes).await {
        Err(refused) => *refused,
        Ok(config) if composio_configured(&config) => unsupported(),
        Ok(config) => respond(&config).await,
    };
    caller.respond(answered)
}

async fn catalog(
    State(routes): State<Connectors>,
    method: Method,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
) -> Response {
    without_connection(&routes, &headers, companion, &method, async |_| {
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
    })
    .await
}

async fn connected(
    State(routes): State<Connectors>,
    method: Method,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
) -> Response {
    without_connection(&routes, &headers, companion, &method, async |_| {
        let store = if env("OMB_CREDENTIAL_STORE").as_deref() == Some("unavailable") {
            "unavailable"
        } else {
            "ok"
        };
        answer(
            StatusCode::OK,
            json!({ "configured": false, "credentialStore": store, "services": {} }),
        )
    })
    .await
}

async fn tools(
    State(routes): State<Connectors>,
    method: Method,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
) -> Response {
    without_connection(&routes, &headers, companion, &method, async |_| {
        let services: Value = serde_json::from_str(NATIVE_TOOLS).expect("bundled native tools");
        answer(
            StatusCode::OK,
            json!({ "configured": true, "services": services }),
        )
    })
    .await
}

fn no_route(method: &Method, uri: &Uri) -> Response {
    answer(
        StatusCode::NOT_FOUND,
        json!({ "error": format!("no route: {method} {}", uri.path()) }),
    )
}

fn refuse(status: StatusCode, message: &str) -> Response {
    answer(status, json!({ "error": message }))
}

/// Who holds connected apps in the person's own Composio project: there is none here to list or choose from.
async fn users(
    State(routes): State<Connectors>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
) -> Response {
    without_connection(&routes, &headers, companion, &method, async |_| {
        match (
            uri.path()
                .strip_prefix("/api/connectors/composio-users")
                .unwrap_or_default(),
            &method,
        ) {
            ("", &Method::GET | &Method::POST) | ("/refresh", &Method::POST) => {
                answer(StatusCode::OK, json!({ "available": false }))
            }
            ("/organizations", &Method::GET | &Method::POST) => unsupported(),
            _ => no_route(&method, &uri),
        }
    })
    .await
}

fn slug(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// `[A-Za-z0-9][A-Za-z0-9_-]{0,127}`
fn account_id(text: &str) -> bool {
    text.len() <= 128 && slug(text) && text.as_bytes()[0].is_ascii_alphanumeric()
}

#[derive(Debug, PartialEq, Eq)]
enum Change {
    Connect,
    Disconnect,
}

fn asked(method: &Method, path: &str) -> Option<Change> {
    let parts: Vec<&str> = path.strip_prefix("/api/connectors/")?.split('/').collect();
    match (method, parts.as_slice()) {
        (&Method::POST, [app, "authorize"]) if slug(app) => Some(Change::Connect),
        (&Method::DELETE, [app]) if slug(app) => Some(Change::Disconnect),
        (&Method::DELETE, [app, "accounts", account]) if slug(app) && account_id(account) => {
            Some(Change::Disconnect)
        }
        _ => None,
    }
}

/// `normalizeAccountAlias`: why this name for the account is refused.
fn alias_refusal(alias: Option<&Value>) -> Option<&'static str> {
    let alias = match alias {
        None | Some(Value::Null) => return None,
        Some(Value::String(text)) if text.is_empty() => return None,
        Some(Value::String(text)) => omb_backend::js_data::trim(text),
        Some(_) => return Some("Account alias must be text"),
    };
    let printable = (1..=ALIAS_MAX).contains(&alias.encode_utf16().count())
        && alias.chars().all(|c| c >= ' ' && c != '\u{7f}');
    (!printable).then_some("Account alias must be 1-64 printable characters")
}

async fn change(
    State(routes): State<Connectors>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    body: Body,
) -> Response {
    without_connection(&routes, &headers, companion, &method, async |_| {
        match asked(&method, uri.path()) {
            None => return no_route(&method, &uri),
            Some(Change::Disconnect) => {}
            Some(Change::Connect) => {
                let Ok(bytes) = to_bytes(body, BODY_MAX).await else {
                    return refuse(StatusCode::PAYLOAD_TOO_LARGE, "body too large");
                };
                let body = if bytes.is_empty() {
                    json!({})
                } else {
                    match omb_backend::json_input::from_slice::<Value>(&bytes) {
                        Ok(body) => body,
                        Err(_) => return refuse(StatusCode::BAD_REQUEST, "invalid JSON body"),
                    }
                };
                if let Some(refusal) = alias_refusal(body.get("alias")) {
                    return refuse(StatusCode::BAD_REQUEST, refusal);
                }
            }
        }
        refuse(StatusCode::INTERNAL_SERVER_ERROR, NO_SERVICE)
    })
    .await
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
    fn only_nodes_change_routes_are_read() {
        let asked = |method: Method, path: &str| super::asked(&method, path);
        assert_eq!(
            asked(Method::POST, "/api/connectors/gmail/authorize"),
            Some(Change::Connect)
        );
        assert_eq!(
            asked(Method::DELETE, "/api/connectors/gmail"),
            Some(Change::Disconnect)
        );
        assert_eq!(
            asked(Method::DELETE, "/api/connectors/gmail/accounts/ca_1"),
            Some(Change::Disconnect)
        );
        for (method, path) in [
            (Method::GET, "/api/connectors/gmail"),
            (Method::POST, "/api/connectors/a%2Fb/authorize"),
            (Method::DELETE, "/api/connectors/gmail/accounts/-a"),
            (Method::DELETE, "/api/connectors/gmail/accounts/"),
            (Method::POST, "/api/connectors/gmail/authorize/x"),
        ] {
            assert_eq!(asked(method, path), None, "{path}");
        }
    }

    #[test]
    fn an_account_name_is_checked_as_node_checks_it() {
        let refused = |alias: Value| alias_refusal(Some(&alias));
        assert_eq!(alias_refusal(None), None);
        assert_eq!(refused(json!("")), None);
        assert_eq!(refused(json!(" work ")), None);
        assert_eq!(refused(json!(1)), Some("Account alias must be text"));
        for bad in ["   ".to_owned(), "a\u{7}b".to_owned(), "a".repeat(65)] {
            assert_eq!(
                refused(json!(bad)),
                Some("Account alias must be 1-64 printable characters")
            );
        }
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
