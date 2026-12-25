use super::admin_caller::admitted;
use super::integration_http::{Call, Failure, send};
use super::{CompanionRead, folder};
use crate::desktop::Desktop;
use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use omb_backend::icloud_calendar::caldav::{self, Results, Unreadable};
use omb_backend::icloud_calendar::{
    ACCOUNT_FILE, Account, CONNECT_INPUT_REFUSAL, ConnectRequest, KEY_FILE, account_text,
    connect_refusal, key_from_file, open, parse_account, parse_connect_request, seal,
};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;
use url::Url;
use zeroize::Zeroizing;

const MAX_BODY: usize = 8_192;
const MAX_SEALED: usize = 64 * 1024;
const ANSWER_MAX: usize = 8 * 1024 * 1024;
const REDIRECTS: usize = 5;
const STAGING: &str = ".icloud-calendar-";
const SIGN_IN_HELP: &str = "iCloud didn't accept this Apple ID and password. It needs an app-specific password, made at account.apple.com under Sign-In and Security, not your Apple ID's own password.";
const CHANGED_MEANWHILE: &str = "iCloud Calendar was connected or disconnected elsewhere while this was checking. Look at its card and try again if needed.";

static PROPFIND: LazyLock<Method> =
    LazyLock::new(|| Method::from_bytes(b"PROPFIND").expect("method name"));

#[derive(Clone)]
struct ICloudRoutes {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    warned: Arc<AtomicBool>,
    /// Raised by every connect and disconnect, so a connect that finishes after a later one saves nothing.
    generation: Arc<AtomicU64>,
}

pub(super) fn router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    Router::new()
        .route("/api/icloud-calendar", any(serve))
        .with_state(ICloudRoutes {
            desktop,
            lease,
            warned: Arc::default(),
            generation: Arc::default(),
        })
}

fn answer(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn unavailable() -> Response {
    answer(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({ "error": "iCloud Calendar could not be read or saved" }),
    )
}

/// `new Date(ms).toISOString()`; None where Node's would throw.
fn iso(ms: f64) -> Option<String> {
    let whole = ms.trunc();
    if !whole.is_finite() || whole.abs() > 8.64e15 {
        return None;
    }
    let at = jiff::Timestamp::from_millisecond(whole as i64).ok()?;
    Some(at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
}

/// `ICloudCalendarStore.get`: an unreadable file or key reads as no sign-in, with one warning per process.
fn account(routes: &ICloudRoutes, lease: &WorkspaceLease) -> io::Result<Option<Account>> {
    lease.ensure_current()?;
    let root = lease.open_root()?;
    let sealed = match folder::read(&root, ACCOUNT_FILE, MAX_SEALED) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) if error.kind() == io::ErrorKind::FileTooLarge => Vec::new(),
        Err(error) => return Err(error),
    };
    let key = folder::read(&root, KEY_FILE, 4_096)
        .ok()
        .and_then(|bytes| key_from_file(&String::from_utf8_lossy(&bytes)));
    let opened = key
        .and_then(|key| open(&sealed, &key))
        .and_then(|plain| parse_account(&plain));
    if opened.is_none() && !routes.warned.swap(true, Ordering::Relaxed) {
        eprintln!("iCloud Calendar: the saved sign-in could not be opened; connect it again");
    }
    Ok(opened)
}

fn status(account: Option<&Account>) -> Option<Value> {
    let Some(account) = account else {
        return Some(json!({ "state": "signed-out" }));
    };
    let mut view = serde_json::Map::new();
    view.insert("appleId".into(), json!(account.apple_id));
    view.insert("connectedAt".into(), json!(iso(account.connected_at)?));
    if let Some(problem) = &account.problem {
        view.insert("problem".into(), json!(problem));
    }
    Some(json!({ "state": "connected", "account": view }))
}

fn status_answer(account: Option<&Account>) -> Response {
    match status(account) {
        Some(body) => answer(StatusCode::OK, body),
        None => answer(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": "Invalid time value" }),
        ),
    }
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

#[derive(Debug, PartialEq, Eq)]
enum Refused {
    SignIn,
    Text(String),
}

impl From<Unreadable> for Refused {
    fn from(unreadable: Unreadable) -> Self {
        Self::Text(unreadable.text().to_owned())
    }
}

fn refused(text: &str) -> Refused {
    Refused::Text(text.to_owned())
}

/// Security invariant: the Apple ID and password go only to https addresses on icloud.com, a redirect included.
struct CalDav {
    authorization: Zeroizing<String>,
}

impl CalDav {
    fn new(apple_id: &str, password: &str) -> Self {
        let login = Zeroizing::new(format!("{apple_id}:{password}"));
        Self {
            authorization: Zeroizing::new(format!("Basic {}", STANDARD.encode(login.as_bytes()))),
        }
    }

    async fn propfind(&self, url: &Url, depth: &str, props: &str) -> Result<Results, Refused> {
        let mut at = url.clone();
        let body = caldav::propfind(props);
        for _ in 0..=REDIRECTS {
            if !caldav::trusted(&at) {
                return Err(Refused::Text(format!(
                    "The iCloud calendar server pointed to {}, which isn't iCloud, so the Apple ID wasn't sent there.",
                    at.origin().ascii_serialization()
                )));
            }
            let mut call = Call::new(PROPFIND.clone(), at.as_str());
            call.limit = ANSWER_MAX;
            call.headers = vec![
                ("authorization", self.authorization.to_string()),
                ("depth", depth.to_owned()),
                (
                    "content-type",
                    "application/xml; charset=\"utf-8\"".to_owned(),
                ),
            ];
            call.body = body.clone().into_bytes();
            let answer = send(call).await.map_err(|failure| {
                let why = match failure {
                    Failure::Timeout => "it didn't answer in 30 seconds",
                    Failure::TooLarge => "its answer was too large",
                    Failure::Insecure => "the connection was not secure",
                    _ => "the connection failed",
                };
                Refused::Text(format!("Couldn't reach the iCloud calendar server: {why}"))
            })?;
            match answer.status {
                401 | 403 => return Err(Refused::SignIn),
                207 => return Ok(Results::parse(&String::from_utf8_lossy(&answer.body))?),
                301 | 302 | 307 | 308 => {
                    let next = answer
                        .header("location")
                        .and_then(|location| at.join(location).ok());
                    at = next.ok_or_else(|| {
                        refused("The iCloud calendar server answered with a redirect to nowhere.")
                    })?;
                }
                status => {
                    return Err(Refused::Text(format!(
                        "The iCloud calendar server answered {status} to PROPFIND."
                    )));
                }
            }
        }
        Err(refused(
            "Couldn't reach the iCloud calendar server: it redirected too many times",
        ))
    }

    /// The names of the account's event calendars, once iCloud has taken the password.
    async fn calendars(&self) -> Result<Vec<String>, Refused> {
        let unreadable =
            || refused("The iCloud calendar server sent an address that can't be read.");
        let start = Url::parse(caldav::ORIGIN).expect("iCloud address");
        let me = self.propfind(&start, "0", caldav::PRINCIPAL).await?;
        let principal = me.principal().ok_or_else(|| {
            refused("The iCloud calendar server didn't say which account this is.")
        })?;
        let principal = start.join(principal).map_err(|_| unreadable())?;
        let account = self.propfind(&principal, "0", caldav::HOME).await?;
        let home = account.home().ok_or_else(|| {
            refused("The iCloud calendar server didn't say where this account's calendars are.")
        })?;
        let home = principal.join(home).map_err(|_| unreadable())?;
        let listed = self.propfind(&home, "1", caldav::CALENDARS).await?;
        listed.calendar_names(&home).ok_or_else(unreadable)
    }
}

/// `put`: the account sealed under the key in its own private file, made on the first sign-in.
fn save(lease: &WorkspaceLease, account: &Account) -> io::Result<()> {
    lease.ensure_current()?;
    let root = lease.open_root()?;
    let kept = match folder::read(&root, KEY_FILE, 4_096) {
        Ok(bytes) => key_from_file(&String::from_utf8_lossy(&bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let key = match kept {
        Some(key) => Zeroizing::new(key),
        None => {
            let mut bytes = Zeroizing::new([0u8; 32]);
            getrandom::fill(bytes.as_mut()).map_err(io::Error::other)?;
            let key: Zeroizing<String> =
                Zeroizing::new(bytes.iter().map(|byte| format!("{byte:02x}")).collect());
            let line = Zeroizing::new(format!("{}\n", *key));
            folder::write_private_atomic(&root, KEY_FILE, STAGING, line.as_bytes())?;
            key
        }
    };
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).map_err(io::Error::other)?;
    let sealed = seal(account_text(account).as_bytes(), &key, nonce);
    folder::write_private_atomic(&root, ACCOUNT_FILE, STAGING, &sealed)
}

/// Nothing is saved until iCloud took the password and listed the calendars; the lease is free while it answers.
async fn connect(routes: &ICloudRoutes, request: &ConnectRequest) -> Response {
    let apple_id = omb_backend::js_data::trim(&request.apple_id);
    let password = omb_backend::js_data::trim(&request.password);
    let mine = routes.generation.fetch_add(1, Ordering::SeqCst) + 1;
    let calendars = match CalDav::new(apple_id, password).calendars().await {
        Ok(calendars) => calendars,
        Err(refused) => {
            let error = match refused {
                Refused::SignIn => SIGN_IN_HELP.to_owned(),
                Refused::Text(text) => text,
            };
            return answer(StatusCode::OK, json!({ "ok": false, "error": error }));
        }
    };
    let lease = routes.lease.lock().await;
    if routes.generation.load(Ordering::SeqCst) != mine {
        return answer(
            StatusCode::OK,
            json!({ "ok": false, "error": CHANGED_MEANWHILE }),
        );
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO);
    let account = Account {
        apple_id: apple_id.to_owned(),
        password: Zeroizing::new(password.to_owned()),
        connected_at: now.as_millis() as f64,
        problem: None,
    };
    if save(&lease, &account).is_err() {
        return unavailable();
    }
    match status(Some(&account)) {
        Some(mut shown) => answer(
            StatusCode::OK,
            json!({ "ok": true, "account": shown["account"].take(), "calendars": calendars }),
        ),
        None => unavailable(),
    }
}

async fn serve(
    State(routes): State<ICloudRoutes>,
    method: Method,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    body: Body,
) -> Response {
    let caller = match admitted(&routes.desktop, &headers, &companion, &method) {
        Ok(caller) => caller,
        Err(refusal) => return *refusal,
    };
    let answered = handle(&routes, method, headers, body).await;
    caller.respond(answered)
}

async fn handle(routes: &ICloudRoutes, method: Method, headers: HeaderMap, body: Body) -> Response {
    match method {
        Method::GET => {
            let lease = routes.lease.lock().await;
            match account(&routes, &lease) {
                Ok(account) => status_answer(account.as_ref()),
                Err(_) => unavailable(),
            }
        }
        Method::DELETE => {
            let lease = routes.lease.lock().await;
            routes.generation.fetch_add(1, Ordering::SeqCst);
            let removed = account(&routes, &lease).and_then(|account| {
                if account.is_some() {
                    folder::remove(&lease.open_root()?, ACCOUNT_FILE)?;
                }
                Ok(())
            });
            match removed {
                Ok(()) => status_answer(None),
                Err(_) => unavailable(),
            }
        }
        Method::POST => {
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
            let Some(request) = parse_connect_request(&body) else {
                return answer(
                    StatusCode::BAD_REQUEST,
                    json!({ "error": CONNECT_INPUT_REFUSAL }),
                );
            };
            if let Some(refusal) = connect_refusal(&request) {
                return answer(StatusCode::OK, json!({ "ok": false, "error": refusal }));
            }
            connect(routes, &request).await
        }
        _ => answer(
            StatusCode::METHOD_NOT_ALLOWED,
            json!({ "error": "method not allowed" }),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connected_at_reads_as_node_prints_it() {
        assert_eq!(iso(0.0).as_deref(), Some("1970-01-01T00:00:00.000Z"));
        assert_eq!(
            iso(1_766_656_800_123.9).as_deref(),
            Some("2025-12-25T10:00:00.123Z")
        );
        assert_eq!(iso(8.64e15 + 1.0), None);
    }
}
