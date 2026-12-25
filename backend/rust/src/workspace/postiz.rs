use super::folder;
use crate::desktop::Desktop;
use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use omb_backend::postiz::{self, AuthState, Entry, How, KeyCheckInput};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

mod config_save;

const MAX_BODY: usize = 8_192;
const MAX_CONFIG: usize = 16 * 1024 * 1024;
const OAUTH_FILE: &str = "mcp-oauth.json";
const SEALED_OAUTH_FILE: &str = "mcp-oauth.sealed";

#[derive(Clone)]
struct PostizRoutes {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    directory: PathBuf,
}

pub(super) fn router(
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    directory: PathBuf,
) -> Router {
    Router::new()
        .route("/api/postiz", any(serve))
        .route("/api/postiz/{*rest}", any(serve))
        .with_state(PostizRoutes {
            desktop,
            lease,
            directory,
        })
}

fn answer(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn unavailable() -> Response {
    answer(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({ "error": "The Postiz connection could not be read or saved" }),
    )
}

fn not_ported(what: &str) -> Response {
    answer(
        StatusCode::NOT_IMPLEMENTED,
        json!({ "error": format!("This backend does not {what} yet, so nothing was changed.") }),
    )
}

fn taken() -> Response {
    answer(
        StatusCode::CONFLICT,
        json!({ "error": postiz::TAKEN, "code": "taken" }),
    )
}

/// Desktop builds only: plain http to this computer's own Postiz is allowed.
const LOOPBACK: bool = true;

struct Read {
    config: Value,
    key: String,
    cloud: String,
    oauth: Option<Value>,
}

impl Read {
    fn status(&self) -> Value {
        let oauth = self.oauth.clone().unwrap_or_else(|| json!({}));
        postiz::status(&self.config, &self.key, &self.cloud, |url| {
            postiz::auth_state(&oauth, postiz::SERVER, url)
        })
    }

    fn holds_sign_in(&self) -> bool {
        self.oauth.as_ref().is_some_and(|oauth| {
            oauth["servers"].get(postiz::SERVER).is_some()
                || oauth["spentRefresh"].get(postiz::SERVER).is_some()
        })
    }
}

fn read_json(root: &std::fs::File, name: &str) -> io::Result<Option<Value>> {
    match folder::read(root, name, MAX_CONFIG) {
        Ok(bytes) => {
            let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
            Ok(omb_backend::json_input::from_slice::<Value>(bytes)
                .ok()
                .filter(Value::is_object))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// `None` where the sign-ins are sealed: this backend cannot read them.
fn read(lease: &WorkspaceLease) -> io::Result<Option<Read>> {
    lease.ensure_current()?;
    let root = lease.open_root()?;
    if !matches!(folder::read(&root, SEALED_OAUTH_FILE, 0), Err(error) if error.kind() == io::ErrorKind::NotFound)
    {
        return Ok(None);
    }
    let config = read_json(&root, "config.json")?.unwrap_or_else(|| json!({}));
    let key = match std::env::var("OMB_POSTIZ_API_KEY") {
        Ok(key) => key,
        Err(_) => config["postiz"]["key"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    };
    Ok(Some(Read {
        config,
        key,
        cloud: postiz::cloud(std::env::var("OMB_POSTIZ_CLOUD_URL").ok().as_deref()),
        oauth: read_json(&root, OAUTH_FILE)?,
    }))
}

/// `write(next)`: the whole `mcpServers` map saved with the card's entry set or removed.
fn write(
    routes: &PostizRoutes,
    read: &Read,
    next: Option<Value>,
) -> io::Result<Result<(), String>> {
    let mut servers = read.config["mcpServers"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    match next {
        Some(entry) => servers.insert(postiz::SERVER.into(), entry),
        None => servers.shift_remove(postiz::SERVER),
    };
    let saved = config_save::save_mcp_servers(&routes.directory, servers)?;
    Ok(saved.map_err(|refused| refused.0))
}

async fn body_json(body: Body) -> Result<Value, Box<Response>> {
    let too_large = || {
        answer(
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({ "error": "body too large" }),
        )
    };
    let bytes = to_bytes(body, MAX_BODY + 1)
        .await
        .map_err(|_| too_large())?;
    if bytes.len() > MAX_BODY {
        return Err(Box::new(too_large()));
    }
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    omb_backend::json_input::from_str::<Value>(&String::from_utf8_lossy(&bytes))
        .map_err(|_| {
            answer(
                StatusCode::BAD_REQUEST,
                json!({ "error": "invalid JSON body" }),
            )
        })
        .map_err(Box::new)
}

fn saved(lease: &WorkspaceLease, result: io::Result<Result<(), String>>) -> Response {
    match result {
        Ok(Ok(())) => match read(lease) {
            Ok(Some(read)) => answer(StatusCode::OK, read.status()),
            _ => unavailable(),
        },
        Ok(Err(refused)) => answer(StatusCode::SERVICE_UNAVAILABLE, json!({ "error": refused })),
        Err(_) => unavailable(),
    }
}

async fn serve(
    State(routes): State<PostizRoutes>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let authorized = if method == Method::GET {
        routes.desktop.authorize_read(&headers).map(|_| ())
    } else {
        routes.desktop.authorize_write(&headers)
    };
    if let Err(refusal) = authorized {
        return crate::protocol::refusal_response(refusal);
    }
    let path = uri.path();
    let method_not_allowed = || {
        answer(
            StatusCode::METHOD_NOT_ALLOWED,
            json!({ "error": "method not allowed" }),
        )
    };
    if path != "/api/postiz" && method != Method::POST {
        return method_not_allowed();
    }
    if path == "/api/postiz/key-check" {
        return key_check(&headers, body).await;
    }
    let lease = routes.lease.lock().await;
    let current = match read(&lease) {
        Ok(Some(read)) => read,
        Ok(None) => return not_ported("read sealed MCP sign-ins"),
        Err(_) => return unavailable(),
    };
    match (path, &method) {
        ("/api/postiz", &Method::GET) => answer(StatusCode::OK, current.status()),
        ("/api/postiz", &Method::DELETE) => match postiz::entry(&current.config, &current.cloud) {
            Entry::Taken => taken(),
            Entry::None => answer(StatusCode::OK, current.status()),
            Entry::Card(..) if current.holds_sign_in() => not_ported("sign out of Postiz"),
            Entry::Card(..) => {
                let result = write(&routes, &current, None);
                saved(&lease, result)
            }
        },
        ("/api/postiz", _) => method_not_allowed(),
        ("/api/postiz/sign-in", _) => {
            let url = postiz::sign_in_url(&current.cloud);
            match postiz::entry(&current.config, &current.cloud) {
                Entry::Taken => taken(),
                Entry::Card(server, _) if server.url == url => {
                    answer(StatusCode::OK, current.status())
                }
                _ if current.holds_sign_in() => not_ported("forget an MCP sign-in"),
                _ => {
                    let result = write(
                        &routes,
                        &current,
                        Some(postiz::sign_in_entry(&current.cloud)),
                    );
                    saved(&lease, result)
                }
            }
        }
        ("/api/postiz/check", _) => match postiz::entry(&current.config, &current.cloud) {
            Entry::Card(server, How::SignIn)
                if server.enabled
                    && current.oauth.as_ref().is_some_and(|oauth| {
                        postiz::auth_state(oauth, postiz::SERVER, &server.url)
                            == AuthState::SignedIn
                    }) =>
            {
                not_ported("check a Postiz sign-in")
            }
            Entry::Card(server, How::Key)
                if server.enabled && !omb_backend::js_data::trim(&current.key).is_empty() =>
            {
                not_ported("check a Postiz key")
            }
            _ => answer(StatusCode::OK, current.status()),
        },
        _ => answer(StatusCode::NOT_FOUND, json!({ "error": "not found" })),
    }
}

async fn key_check(headers: &HeaderMap, body: Body) -> Response {
    let json_body = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().starts_with("application/json"));
    if !json_body {
        return answer(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            json!({ "error": "content-type must be application/json" }),
        );
    }
    let body = match body_json(body).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let address = match postiz::key_check_input(&body) {
        KeyCheckInput::KeyAlone => {
            return answer(
                StatusCode::BAD_REQUEST,
                json!({ "error": "Paste the Postiz API key alone.", "errorKey": "serverError.postiz.keyAlone", "code": "key_rejected" }),
            );
        }
        KeyCheckInput::AddressAsText => {
            return answer(
                StatusCode::BAD_REQUEST,
                json!({ "error": "Send the Postiz address as text.", "errorKey": "serverError.postiz.addressAsText", "code": "address" }),
            );
        }
        KeyCheckInput::Ready { address, .. } => address,
    };
    let cloud = postiz::cloud(std::env::var("OMB_POSTIZ_CLOUD_URL").ok().as_deref());
    if let Err(refusal) = postiz::address(address.as_deref(), LOOPBACK, &cloud) {
        return answer(
            StatusCode::BAD_REQUEST,
            json!({ "ok": false, "error": refusal.text(), "code": "address", "errorKey": refusal.key() }),
        );
    }
    not_ported("check a key with Postiz")
}
