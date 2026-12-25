use super::admin_caller::admitted;
use super::mcp_probe::{self, Refused};
use super::{CompanionRead, folder};
use crate::desktop::Desktop;
use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use omb_backend::mcp_oauth;
use omb_backend::mcp_oauth::disk::McpSignIns;
use omb_backend::postiz::{self, AuthState, Entry, How, KeyCheckInput};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as Lock};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

mod config_save;

const MAX_BODY: usize = 8_192;
const MAX_CONFIG: usize = 16 * 1024 * 1024;
const KEY_CHECK: Duration = Duration::from_secs(15);
const RECHECK: Duration = Duration::from_secs(5 * 60);

/// What the checks since start found: when the saved connection was last asked, and the keys Postiz refused. Security:
/// a refused key is remembered only as a digest.
#[derive(Default)]
struct Checks {
    at: Option<Instant>,
    refused: HashSet<[u8; 32]>,
}

fn mark_of(url: &str, key: &str) -> [u8; 32] {
    let pair = serde_json::to_string(&[url, key]).expect("strings serialize");
    Sha256::digest(pair.as_bytes()).into()
}

#[derive(Clone)]
struct PostizRoutes {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    directory: PathBuf,
    sign_ins: Arc<McpSignIns>,
    checks: Arc<Lock<Checks>>,
}

pub(super) fn router(
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    directory: PathBuf,
    sign_ins: Arc<McpSignIns>,
) -> Router {
    Router::new()
        .route("/api/postiz", any(serve))
        .route("/api/postiz/{*rest}", any(serve))
        .with_state(PostizRoutes {
            desktop,
            lease,
            directory,
            sign_ins,
            checks: Arc::default(),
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
    root: File,
}

impl Read {
    fn auth_state(&self, routes: &PostizRoutes, url: &str) -> io::Result<AuthState> {
        match routes
            .sign_ins
            .auth_state(&self.root, postiz::SERVER, url)?
        {
            Ok(mcp_oauth::AuthState::SignedIn) => Ok(AuthState::SignedIn),
            Ok(mcp_oauth::AuthState::NeedsSignIn) => Ok(AuthState::NeedsSignIn),
            Ok(mcp_oauth::AuthState::None) | Err(_) => Ok(AuthState::None),
        }
    }

    fn status(&self, routes: &PostizRoutes) -> io::Result<Value> {
        let entry = postiz::entry(&self.config, &self.cloud);
        let auth = match &entry {
            Entry::Card(server, How::SignIn) => self.auth_state(routes, &server.url)?,
            _ => AuthState::None,
        };
        let mut status = postiz::status(&self.config, &self.key, &self.cloud, |_| auth);
        let key = omb_backend::js_data::trim(&self.key);
        if let Entry::Card(server, How::Key) = &entry
            && !key.is_empty()
            && routes
                .checks
                .lock()
                .expect("postiz checks")
                .refused
                .contains(&mark_of(&server.url, key))
        {
            status["state"] = json!("key-refused");
        }
        Ok(status)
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

fn read(lease: &WorkspaceLease) -> io::Result<Read> {
    lease.ensure_current()?;
    let root = lease.open_root()?;
    let config = read_json(&root, "config.json")?.unwrap_or_else(|| json!({}));
    let key = match std::env::var("OMB_POSTIZ_API_KEY") {
        Ok(key) => key,
        Err(_) => config["postiz"]["key"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    };
    Ok(Read {
        config,
        key,
        cloud: postiz::cloud(std::env::var("OMB_POSTIZ_CLOUD_URL").ok().as_deref()),
        root,
    })
}

/// `write(next)`: the whole `mcpServers` map saved with the card's entry set or removed. A sign-in belongs to one
/// address, so it goes with the entry it was for.
fn write(
    routes: &PostizRoutes,
    read: &Read,
    next: Option<Value>,
) -> io::Result<Result<(), String>> {
    let address = |entry: &Value| entry["url"].as_str().map(str::to_owned);
    let kept = next
        .as_ref()
        .is_some_and(|next| address(next) == address(&read.config["mcpServers"][postiz::SERVER]));
    let mut servers = read.config["mcpServers"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    match next {
        Some(entry) => servers.insert(postiz::SERVER.into(), entry),
        None => servers.shift_remove(postiz::SERVER),
    };
    if let Err(refused) = config_save::save_mcp_servers(&routes.directory, servers)? {
        return Ok(Err(refused.0));
    }
    if !kept {
        // `postiz` is never a Google service's name, the only one this store leaves to Node.
        let _ = routes.sign_ins.forget(&read.root, postiz::SERVER)?;
    }
    routes.checks.lock().expect("postiz checks").at = None;
    Ok(Ok(()))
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

fn shown(routes: &PostizRoutes, read: &Read) -> Response {
    match read.status(routes) {
        Ok(status) => answer(StatusCode::OK, status),
        Err(_) => unavailable(),
    }
}

fn saved(
    routes: &PostizRoutes,
    lease: &WorkspaceLease,
    result: io::Result<Result<(), String>>,
) -> Response {
    match result {
        Ok(Ok(())) => match read(lease) {
            Ok(read) => shown(routes, &read),
            Err(_) => unavailable(),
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
    companion: Option<Extension<CompanionRead>>,
    body: Body,
) -> Response {
    let caller = match admitted(&routes.desktop, &headers, &companion, &method) {
        Ok(caller) => caller,
        Err(refusal) => return *refusal,
    };
    let answered = handle(&routes, method, uri, headers, body).await;
    caller.respond(answered)
}

async fn handle(
    routes: &PostizRoutes,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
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
    if path == "/api/postiz/check" {
        return recheck(routes).await;
    }
    let lease = routes.lease.lock().await;
    let Ok(current) = read(&lease) else {
        return unavailable();
    };
    let entry = postiz::entry(&current.config, &current.cloud);
    match (path, &method) {
        ("/api/postiz", &Method::GET) => shown(routes, &current),
        ("/api/postiz", &Method::DELETE) => match entry {
            Entry::Taken => taken(),
            Entry::None => shown(routes, &current),
            Entry::Card(server, _) => {
                drop(lease);
                if routes
                    .sign_ins
                    .sign_out(&current.root, postiz::SERVER, &server.url, None)
                    .await
                    .is_err()
                {
                    return unavailable();
                }
                let lease = routes.lease.lock().await;
                let Ok(current) = read(&lease) else {
                    return unavailable();
                };
                match postiz::entry(&current.config, &current.cloud) {
                    Entry::Card(..) => {
                        let result = write(routes, &current, None);
                        saved(routes, &lease, result)
                    }
                    Entry::Taken => taken(),
                    Entry::None => shown(routes, &current),
                }
            }
        },
        ("/api/postiz", _) => method_not_allowed(),
        ("/api/postiz/sign-in", _) => match entry {
            Entry::Taken => taken(),
            Entry::Card(server, _) if server.url == postiz::sign_in_url(&current.cloud) => {
                shown(routes, &current)
            }
            _ => {
                let next = postiz::sign_in_entry(&current.cloud);
                let result = write(routes, &current, Some(next));
                saved(routes, &lease, result)
            }
        },
        _ => answer(StatusCode::NOT_FOUND, json!({ "error": "not found" })),
    }
}

/// The saved connection asked again, at most every few minutes: a revoked sign-in asks for a new one, a revoked key
/// shows as refused. The lease is free while Postiz answers.
async fn recheck(routes: &PostizRoutes) -> Response {
    let current = {
        let lease = routes.lease.lock().await;
        match read(&lease) {
            Ok(read) => read,
            Err(_) => return unavailable(),
        }
    };
    let (server, how) = match postiz::entry(&current.config, &current.cloud) {
        Entry::Card(server, how @ (How::SignIn | How::Key)) if server.enabled => (server, how),
        _ => return shown(routes, &current),
    };
    let lately = routes
        .checks
        .lock()
        .expect("postiz checks")
        .at
        .is_some_and(|at| at.elapsed() < RECHECK);
    if lately {
        return shown(routes, &current);
    }
    let secret = if how == How::Key {
        Some(omb_backend::js_data::trim(&current.key).to_owned()).filter(|key| !key.is_empty())
    } else {
        match routes
            .sign_ins
            .access_token(&current.root, postiz::SERVER, &server.url, None)
            .await
        {
            Ok(token) => token.unwrap_or_default(),
            Err(_) => return unavailable(),
        }
    };
    let Some(secret) = secret else {
        return shown(routes, &current);
    };
    routes.checks.lock().expect("postiz checks").at = Some(Instant::now());
    let checked = mcp_probe::tools(&server.url, &format!("Bearer {secret}"), KEY_CHECK).await;
    if how == How::Key {
        let mark = mark_of(&server.url, &secret);
        let mut checks = routes.checks.lock().expect("postiz checks");
        match checked {
            Ok(_) => {
                checks.refused.remove(&mark);
            }
            Err(Refused::Keys) => {
                checks.refused.insert(mark);
            }
            Err(_) => {}
        }
    } else if checked == Err(Refused::Keys)
        && routes
            .sign_ins
            .mark_needs_sign_in(&current.root, postiz::SERVER, &server.url)
            .is_err()
    {
        return unavailable();
    }
    match (current.status(routes), checked) {
        (Ok(mut status), Ok(tools)) => {
            status["tools"] = json!(tools);
            answer(StatusCode::OK, status)
        }
        (Ok(status), Err(_)) => answer(StatusCode::OK, status),
        (Err(_), _) => unavailable(),
    }
}

/// `keyCheckRefusal`: what a failed check means to the person.
fn check_refusal(refused: Refused, address: &str) -> Value {
    let host = postiz::host_of(address);
    let (code, error) = match refused {
        Refused::Keys => (
            "key_rejected",
            "Postiz didn't accept this API key. Copy it again from Postiz → Settings → Public API."
                .to_owned(),
        ),
        Refused::Unreachable => (
            "unreachable",
            format!("Couldn't reach a Postiz server at {host}. Check the address and try again."),
        ),
        Refused::NotMcp => (
            "not_postiz",
            format!(
                "{host} didn't answer like Postiz. Check the address. Postiz Cloud's is https://api.postiz.com."
            ),
        ),
    };
    json!({ "ok": false, "error": error, "code": code })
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
    let (address, key) = match postiz::key_check_input(&body) {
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
        KeyCheckInput::Ready { address, key } => (address, key),
    };
    let cloud = postiz::cloud(std::env::var("OMB_POSTIZ_CLOUD_URL").ok().as_deref());
    let address = match postiz::address(address.as_deref(), LOOPBACK, &cloud) {
        Ok(address) => address,
        Err(refusal) => {
            return answer(
                StatusCode::BAD_REQUEST,
                json!({ "ok": false, "error": refusal.text(), "code": "address", "errorKey": refusal.key() }),
            );
        }
    };
    match mcp_probe::tools(
        &postiz::key_url(&address),
        &format!("Bearer {key}"),
        KEY_CHECK,
    )
    .await
    {
        Ok(tools) => answer(StatusCode::OK, json!({ "ok": true, "tools": tools })),
        Err(refused) => answer(StatusCode::BAD_REQUEST, check_refusal(refused, &address)),
    }
}
