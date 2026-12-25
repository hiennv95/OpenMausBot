//! An MCP server's sign-in routes (pinned Node server/routes/mcp-servers.ts, `/api/mcp/servers/<name>/sign-in|sign-out`):
//! sign-out, which forgets the sign-in here and ends its grant at the server, and the routes that follow a sign-in in
//! progress. This backend starts no browser sign-in, so none is ever in progress here.
use crate::desktop::Desktop;
use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use omb_backend::mcp_oauth::ConfiguredClient;
use omb_backend::mcp_oauth::disk::{Lock, McpSignIns, Unsupported};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::fs::File;
use std::io;
use std::sync::Arc;
use tokio::sync::Mutex;

const MAX_CONFIG: usize = 16 * 1024 * 1024;
const MAX_CALLBACK_BODY: usize = 20_480;
const GONE: &str = "This sign-in is no longer available in this browser. Start again.";
const RESERVED: [&str; 13] = [
    "ogb",
    "computer",
    "agents",
    "composio",
    "data",
    "browser",
    "email",
    "icloudcalendar",
    "device",
    "phone",
    "dweb",
    "openmausbot_connectors",
    "openmausbot_phone",
];

/// The MCP server list a sign-out answers with (Node's `mcpServerResponse`), from the module that lists servers.
pub(super) type Listing = Arc<dyn Fn(&File, &McpSignIns) -> io::Result<Value> + Send + Sync>;

#[derive(Clone)]
struct SignInRoutes {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    sign_ins: Arc<McpSignIns>,
    listing: Option<Listing>,
}

pub(super) fn router(
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    sign_ins: Arc<McpSignIns>,
    listing: Option<Listing>,
) -> Router {
    Router::new()
        .route("/api/mcp/servers/{name}/sign-out", any(sign_out))
        .route(
            "/api/mcp/servers/{name}/sign-out/{flow}",
            any(sign_out_flow),
        )
        .route("/api/mcp/servers/{name}/sign-in", any(sign_in))
        .route("/api/mcp/servers/{name}/sign-in/{flow}", any(sign_in_flow))
        .with_state(SignInRoutes {
            desktop,
            lease,
            sign_ins,
            listing,
        })
}

fn answer(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn error(status: StatusCode, text: &str) -> Response {
    answer(status, json!({ "error": text }))
}

fn no_route(method: &Method, uri: &Uri) -> Response {
    error(
        StatusCode::NOT_FOUND,
        &format!("no route: {method} {}", uri.path()),
    )
}

fn unavailable() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "MCP sign-ins could not be read or saved",
    )
}

fn google() -> Response {
    error(
        StatusCode::NOT_IMPLEMENTED,
        "This backend does not keep the Google sign-in yet",
    )
}

/// Node's route pattern for a server name: `[a-z][a-z0-9_-]{0,31}`.
fn route_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|first| first.is_ascii_lowercase())
        && name.len() <= 32
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn route_flow(flow: &str) -> bool {
    flow.len() == 36
        && flow
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-')
}

enum Entry {
    Missing,
    NotRemote,
    Elsewhere(String),
    Remote {
        url: String,
        oauth: Option<ConfiguredClient>,
    },
}

/// The checks `parseStoredMcpServer` and the route make before a sign-in route acts: an entry that is there, reached by
/// URL, and run here.
fn entry(config: &Value, name: &str) -> Entry {
    if RESERVED.contains(&name) {
        return Entry::Missing;
    }
    let Some(raw) = config
        .pointer("/mcpServers")
        .and_then(|servers| servers.get(name))
    else {
        return Entry::Missing;
    };
    let Some(object) = raw.as_object() else {
        return Entry::Missing;
    };
    let remote = object.contains_key("url")
        || matches!(
            object.get("type").and_then(Value::as_str),
            Some("http" | "sse")
        );
    if !remote {
        return if object
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(|command| !command.trim().is_empty())
        {
            Entry::NotRemote
        } else {
            Entry::Missing
        };
    }
    let Some(url) = object.get("url").and_then(Value::as_str) else {
        return Entry::Missing;
    };
    if let Some(runs_on) = object.get("runsOn") {
        return match runs_on.get("label").and_then(Value::as_str).map(str::trim) {
            Some(label) if !label.is_empty() => Entry::Elsewhere(label.to_owned()),
            _ => Entry::Missing,
        };
    }
    let oauth = object
        .get("oauth")
        .and_then(Value::as_object)
        .map(|oauth| ConfiguredClient {
            client_id: oauth
                .get("clientId")
                .and_then(Value::as_str)
                .map(str::to_owned),
            client_secret: oauth
                .get("clientSecret")
                .and_then(Value::as_str)
                .map(str::to_owned),
        });
    Entry::Remote {
        url: url.to_owned(),
        oauth,
    }
}

fn not_found(name: &str) -> Response {
    error(
        StatusCode::NOT_FOUND,
        &format!(
            "MCP server \"{name}\" not found. It may have been removed: check Apps → MCP servers."
        ),
    )
}

/// The lease is held only while the root is opened and config.json read; the root stays open for the request.
async fn open(
    routes: &SignInRoutes,
    name: &str,
) -> Result<(File, String, Option<ConfiguredClient>), Box<Response>> {
    let lease = routes.lease.lock().await;
    lease.ensure_current().map_err(|_| unavailable())?;
    let root = lease.open_root().map_err(|_| unavailable())?;
    drop(lease);
    let config = match super::folder::read(&root, "config.json", MAX_CONFIG) {
        Ok(bytes) => omb_backend::json_input::from_str::<Value>(&String::from_utf8_lossy(&bytes))
            .unwrap_or_else(|_| json!({})),
        Err(error) if error.kind() == io::ErrorKind::NotFound => json!({}),
        Err(_) => return Err(Box::new(unavailable())),
    };
    match entry(&config, name) {
        Entry::Missing => Err(Box::new(not_found(name))),
        Entry::NotRemote => Err(Box::new(error(
            StatusCode::BAD_REQUEST,
            "Only servers reached by URL can be signed in to.",
        ))),
        Entry::Elsewhere(label) => Err(Box::new(error(
            StatusCode::CONFLICT,
            &format!("This server runs on {label}, so it isn't started here."),
        ))),
        Entry::Remote { url, oauth } => Ok((root, url, oauth)),
    }
}

fn authorize(
    routes: &SignInRoutes,
    method: &Method,
    headers: &HeaderMap,
) -> Result<(), Box<Response>> {
    let authorized = if *method == Method::GET {
        routes.desktop.authorize_read(headers).map(drop)
    } else {
        routes.desktop.authorize_write(headers)
    };
    authorized.map_err(|refusal| Box::new(crate::protocol::refusal_response(refusal)))
}

async fn sign_out(
    State(routes): State<SignInRoutes>,
    Path(name): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if !route_name(&name) {
        return no_route(&method, &uri);
    }
    if let Err(refused) = authorize(&routes, &method, &headers) {
        return *refused;
    }
    let (root, url, oauth) = match open(&routes, &name).await {
        Ok(opened) => opened,
        Err(response) => return *response,
    };
    if method != Method::POST {
        return error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    let Some(listing) = routes.listing.clone() else {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "This backend does not list MCP servers yet",
        );
    };
    match routes
        .sign_ins
        .sign_out(&root, &name, &url, oauth.as_ref())
        .await
    {
        Ok(Ok(_)) => {}
        Ok(Err(Unsupported::GoogleSignIn)) => return google(),
        Err(_) => return unavailable(),
    }
    match listing(&root, &routes.sign_ins) {
        Ok(body) => answer(StatusCode::OK, body),
        Err(_) => unavailable(),
    }
}

async fn sign_out_flow(
    State(routes): State<SignInRoutes>,
    Path((name, flow)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if !route_name(&name) || !route_flow(&flow) {
        return no_route(&method, &uri);
    }
    if let Err(refused) = authorize(&routes, &method, &headers) {
        return *refused;
    }
    match open(&routes, &name).await {
        Ok(_) => error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed"),
        Err(response) => *response,
    }
}

async fn sign_in(
    State(routes): State<SignInRoutes>,
    Path(name): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if !route_name(&name) {
        return no_route(&method, &uri);
    }
    if let Err(refused) = authorize(&routes, &method, &headers) {
        return *refused;
    }
    let (root, url, _) = match open(&routes, &name).await {
        Ok(opened) => opened,
        Err(response) => return *response,
    };
    match method {
        Method::DELETE => error(StatusCode::NOT_FOUND, GONE),
        Method::POST => start(&routes, &root, &name, &url),
        _ => error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed"),
    }
}

/// `start` refuses first when no sign-in could be kept; past that, a browser sign-in is Node's alone.
fn start(routes: &SignInRoutes, root: &File, name: &str, url: &str) -> Response {
    if omb_backend::mcp_oauth::google_service(name, url) {
        return google();
    }
    match routes.sign_ins.disk(root).lock() {
        Ok(Some(lock)) => {
            let (key, text) = match lock {
                Lock::Keys => (
                    "serverError.mcp.signInsLocked",
                    "Sign-ins are locked because the app couldn't read its saved keys this launch. Restart the app. If this keeps happening, use Reset saved keys and sign in again.",
                ),
                Lock::Read => (
                    "serverError.mcp.signInsUnreadable",
                    "Saved sign-ins couldn't be read just now, so this sign-in can't be saved. Restart the app and try again.",
                ),
            };
            answer(
                StatusCode::CONFLICT,
                json!({ "error": text, "errorKey": key }),
            )
        }
        Ok(None) => error(
            StatusCode::NOT_IMPLEMENTED,
            "This backend does not start MCP sign-ins yet",
        ),
        Err(_) => unavailable(),
    }
}

async fn sign_in_flow(
    State(routes): State<SignInRoutes>,
    Path((name, flow)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if !route_name(&name) || !route_flow(&flow) {
        return no_route(&method, &uri);
    }
    if let Err(refused) = authorize(&routes, &method, &headers) {
        return *refused;
    }
    if let Err(response) = open(&routes, &name).await {
        return *response;
    }
    match method {
        Method::GET | Method::DELETE => error(StatusCode::NOT_FOUND, GONE),
        Method::POST => {
            let json_body = headers
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.to_ascii_lowercase().starts_with("application/json"));
            if !json_body {
                return error(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    "content-type must be application/json",
                );
            }
            let Ok(bytes) = to_bytes(body, MAX_CALLBACK_BODY + 1).await else {
                return error(StatusCode::PAYLOAD_TOO_LARGE, "body too large");
            };
            if bytes.len() > MAX_CALLBACK_BODY {
                return error(StatusCode::PAYLOAD_TOO_LARGE, "body too large");
            }
            let parsed = if bytes.is_empty() {
                Ok(json!({}))
            } else {
                omb_backend::json_input::from_str::<Value>(&String::from_utf8_lossy(&bytes))
            };
            let Ok(parsed) = parsed else {
                return error(StatusCode::BAD_REQUEST, "invalid JSON body");
            };
            if !parsed.get("callbackUrl").is_some_and(Value::is_string) {
                return error(
                    StatusCode::BAD_REQUEST,
                    "A complete callbackUrl is required.",
                );
            }
            error(StatusCode::NOT_FOUND, GONE)
        }
        _ => error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_flows_follow_node_route_patterns() {
        assert!(route_name("a") && route_name("my-server_2"));
        assert!(
            !route_name("A")
                && !route_name("2a")
                && !route_name("")
                && !route_name(&"a".repeat(33))
        );
        assert!(route_flow("0f8fad5b-d9cb-469f-a165-70867728950e"));
        assert!(!route_flow("0F8FAD5B-D9CB-469F-A165-70867728950E"));
    }

    #[test]
    fn only_a_url_server_run_here_can_sign_in() {
        let config = json!({ "mcpServers": {
            "remote": { "url": "https://a.example/mcp", "oauth": { "clientId": "c" } },
            "local": { "command": "npx" },
            "lent": { "url": "https://b.example/mcp", "runsOn": { "environmentId": "e", "label": "Ann's Mac" } },
            "broken": { "type": "http" },
            "email": { "url": "https://c.example/mcp" },
        } });
        assert!(
            matches!(entry(&config, "remote"), Entry::Remote { url, oauth: Some(_) } if url == "https://a.example/mcp")
        );
        assert!(matches!(entry(&config, "local"), Entry::NotRemote));
        assert!(matches!(entry(&config, "lent"), Entry::Elsewhere(label) if label == "Ann's Mac"));
        assert!(matches!(entry(&config, "broken"), Entry::Missing));
        assert!(matches!(entry(&config, "email"), Entry::Missing));
        assert!(matches!(entry(&config, "gone"), Entry::Missing));
    }
}
