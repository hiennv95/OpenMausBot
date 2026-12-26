mod schema;

use super::Workspace;
use crate::desktop::{Desktop, FixturePeer};
use crate::standalone_sessions::{StandaloneAuth, request_source};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use base64::Engine;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use omb_backend::companion::direct::origin::CompanionRead;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use subtle::ConstantTimeEq;

const BASE: &str = "/api/auth/extension-login";
const TTL_MS: u64 = 10 * 60_000;
const UNCOLLECTED_MS: u64 = 2 * 60_000;
const EXPIRED_KEPT_MS: u64 = 2 * 60_000;
const MAX_WAITING: usize = 5;
const MAX_WAITING_PER_SOURCE: usize = 2;
const MAX_CODE_TRIES: u32 = 3;
const ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
const BASE64URL_LENIENT: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::URL_SAFE,
    GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

#[derive(Clone, Copy, PartialEq)]
enum State_ {
    Waiting,
    Allowed,
    Denied,
    Failed,
}

struct Pending {
    id: String,
    code: String,
    device_name: String,
    extension_version: String,
    installation: String,
    renew: bool,
    places: Option<Vec<String>>,
    grant_challenge: String,
    created_at: u64,
    expires_at: u64,
    verifier_hash: Vec<u8>,
    source: String,
    state: State_,
    token: Option<String>,
    session: Option<Value>,
    grants: Vec<Value>,
    failed: Vec<Value>,
    computer_id: Value,
    error: Option<String>,
    answered_at: u64,
    confirmed: bool,
    wrong_codes: u32,
    lapsed: bool,
}

impl Pending {
    fn wire(&self) -> Value {
        let mut wire = json!({
            "id": self.id, "deviceName": self.device_name, "extensionVersion": self.extension_version,
            "installation": self.installation, "renew": self.renew, "grantChallenge": self.grant_challenge,
            "createdAt": self.created_at, "expiresAt": self.expires_at,
        });
        if let Some(places) = &self.places {
            wire["places"] = json!(places);
        }
        wire
    }
}

#[derive(Default)]
struct Book {
    requests: Vec<Pending>,
}

#[derive(Clone)]
struct Login {
    desktop: Arc<Desktop>,
    book: Arc<Mutex<Book>>,
    origins: Arc<BTreeSet<String>>,
    now: fn() -> u64,
    workspace: Option<Arc<Workspace>>,
}

pub(super) fn router(desktop: Arc<Desktop>, workspace: Option<Arc<Workspace>>) -> Router {
    let login = Login {
        desktop,
        book: Arc::default(),
        origins: Arc::new(crate::environment::extension_origins()),
        now: now_ms,
        workspace,
    };
    Router::new()
        .route("/api/auth/extension-login", any(serve))
        .route("/api/auth/extension-login/{*rest}", any(serve))
        .with_state(login)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn answer(status: u16, body: Value) -> Response {
    (
        StatusCode::from_u16(status).expect("status"),
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        Json(body),
    )
        .into_response()
}

fn refuse(status: u16, code: &str, error: &str) -> Response {
    answer(status, json!({ "code": code, "error": error }))
}

fn no_route(method: &Method, path: &str) -> Response {
    answer(
        404,
        json!({ "error": format!("no route: {method} {path}") }),
    )
}

fn digest(value: &str) -> Vec<u8> {
    Sha256::digest(value.as_bytes()).to_vec()
}

fn same(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len() && bool::from(left.ct_eq(right))
}

/// Node's `isLoopbackHost`, which reads the Host header text rather than parsing an authority.
fn loopback_host(host: Option<&str>) -> bool {
    let value = host
        .map(|host| omb_backend::js_data::trim(host).to_lowercase())
        .unwrap_or_default();
    if value.is_empty() {
        return false;
    }
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let hostname = if let Some(rest) = value.strip_prefix('[') {
        let Some(close) = rest.find(']') else {
            return false;
        };
        let after = &rest[close + 1..];
        if !after.is_empty() && !after.strip_prefix(':').is_some_and(digits) {
            return false;
        }
        rest[..close].to_owned()
    } else {
        match (value.find(':'), value.rfind(':')) {
            (Some(first), Some(last)) if first == last => {
                if !digits(&value[first + 1..]) {
                    return false;
                }
                value[..first].to_owned()
            }
            _ => value.clone(),
        }
    };
    if hostname == "localhost" || hostname == "localhost." {
        return true;
    }
    if let Ok(ip) = hostname.parse::<std::net::Ipv4Addr>() {
        return hostname.starts_with("127.") && ip.is_loopback();
    }
    hostname == "::1" || hostname == "0:0:0:0:0:0:0:1"
}

fn clean_name(name: &str) -> String {
    let kept: String = name
        .chars()
        .filter(|c| {
            !(c.is_control()
                || matches!(*c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'))
        })
        .collect();
    let mut taken = 0;
    let cut: String = omb_backend::js_data::trim(&kept)
        .chars()
        .take_while(|c| {
            taken += c.len_utf16();
            taken <= 80
        })
        .collect();
    if cut.is_empty() {
        "Chrome".to_owned()
    } else {
        cut
    }
}

fn matching_code() -> Option<String> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).ok()?;
    let symbols: Vec<char> = bytes
        .iter()
        .map(|byte| ALPHABET[usize::from(*byte) % ALPHABET.len()] as char)
        .collect();
    Some(format!(
        "{}-{}",
        symbols[..4].iter().collect::<String>(),
        symbols[4..].iter().collect::<String>()
    ))
}

fn json_content(headers: &HeaderMap) -> bool {
    let value: Vec<&str> = headers
        .get_all(header::CONTENT_TYPE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect();
    let Some(first) = value.first() else {
        return false;
    };
    let lower = first.to_lowercase();
    lower.strip_prefix("application/json").is_some_and(|rest| {
        rest.chars()
            .next()
            .is_none_or(|next| !(next.is_ascii_alphanumeric() || next == '_'))
    })
}

async fn body_json(body: Body, limit: usize) -> Option<Value> {
    let bytes = to_bytes(body, limit + 1)
        .await
        .ok()
        .filter(|bytes| bytes.len() <= limit)?;
    if bytes.is_empty() {
        return Some(json!({}));
    }
    omb_backend::json_input::from_slice::<Value>(&bytes).ok()
}

pub(super) enum Who {
    /// This computer's desktop app: `main` is its main process (no browser headers), `viewer` is not a paired phone's relay.
    Owner {
        main: bool,
        viewer: bool,
    },
    Loopback,
    Session(crate::standalone_sessions::SessionRead),
}

fn from_browser(headers: &HeaderMap) -> bool {
    headers.contains_key("sec-fetch-site")
        || headers.contains_key("sec-fetch-dest")
        || (headers
            .get(header::UPGRADE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
            && headers.contains_key(header::ORIGIN))
}

fn refusal(refusal: crate::desktop::Refusal) -> Response {
    crate::protocol::refusal_response(refusal)
}

/// What Node's auth gate decides for these routes, which all need the admin scope (renewing also lets MausBot's own
/// session in): a session, or this computer's desktop app, or nothing.
pub(super) fn authorize(
    desktop: &Desktop,
    request: &Request,
    admin_session: bool,
) -> Result<Who, Response> {
    let write = !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    let mut headers = request.headers().clone();
    if !headers.contains_key("x-openmausbot-companion-auth") {
        for name in ["x-openmausbot-companion", "x-openmausbot-companion-device"] {
            headers.remove(name);
        }
    }
    if request.extensions().get::<CompanionRead>().is_some() {
        return Err(refusal(crate::desktop::Refusal::InvalidCompanion));
    }
    if let Some(sessions) = desktop.session_authority() {
        match sessions.read_workspace_session(&headers, admin_session) {
            Err(response) => return Err(*response),
            Ok(Some(grant)) => {
                if write && let Err(response) = grant.require_own_page(&headers) {
                    return Err(*response);
                }
                return Ok(Who::Session(grant));
            }
            Ok(None) => {}
        }
    }
    let peer = if write {
        desktop.authorize_fixture_mutation(&headers)
    } else {
        desktop.authorize_fixture_read(&headers)
    };
    match peer {
        Err(why) => Err(refusal(why)),
        Ok(FixturePeer::Companion) => Err(refusal(crate::desktop::Refusal::InvalidCompanion)),
        Ok(FixturePeer::Local) => {
            let own_page = !from_browser(&headers)
                || headers
                    .get("sec-fetch-site")
                    .and_then(|value| value.to_str().ok())
                    .is_none_or(|site| {
                        matches!(site.trim().to_lowercase().as_str(), "same-origin" | "none")
                    });
            if desktop.authorize_write(&headers).is_ok() && own_page {
                Ok(Who::Owner {
                    main: !from_browser(&headers),
                    viewer: !request.headers().contains_key("x-openmausbot-companion"),
                })
            } else {
                Ok(Who::Loopback)
            }
        }
    }
}

async fn serve(State(login): State<Login>, request: Request) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let rest = path.strip_prefix(BASE).unwrap_or_default().to_owned();
    if method == Method::POST {
        if rest.is_empty() {
            return login.start(request).await;
        }
        if let Some(id) = rest
            .strip_prefix('/')
            .and_then(|tail| tail.strip_suffix("/collect"))
            .filter(|id| {
                id.len() == 24
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            })
        {
            return login.collect(id.to_owned(), request).await;
        }
    }
    if rest == "/renew" {
        if method != Method::POST {
            return match authorize(&login.desktop, &request, true) {
                Err(response) => response,
                Ok(_) => no_route(&method, &path),
            };
        }
        return login.renew(request).await;
    }
    let who = match authorize(&login.desktop, &request, true) {
        Ok(who) => who,
        Err(response) => return response,
    };
    let viewer = matches!(who, Who::Owner { viewer: true, .. });
    let main = matches!(who, Who::Owner { main: true, .. });
    if rest == "/remove" {
        if method != Method::POST {
            return no_route(&method, &path);
        }
        if !main {
            return refuse(
                403,
                "extension_login_desktop_only",
                "only the OpenMausBot desktop app removes MausBot here",
            );
        }
        let Some(installation) = body_json(request.into_body(), 1_024)
            .await
            .as_ref()
            .and_then(schema::remove)
        else {
            return refuse(
                400,
                "extension_login_bad_request",
                "send the installation to remove",
            );
        };
        let Some(sessions) = login.desktop.session_authority() else {
            return refuse(503, "extension_login_failed", "sessions are not available");
        };
        return match sessions.revoke_installation(&installation) {
            Ok(ended) => answer(200, json!({ "ok": true, "ended": ended })),
            Err(_) => refuse(
                500,
                "extension_login_failed",
                "the removal could not be saved",
            ),
        };
    }
    let answered = rest
        .strip_prefix('/')
        .and_then(|tail| tail.split_once('/'))
        .filter(|(id, action)| {
            id.len() == 24
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                && matches!(*action, "allow" | "deny" | "confirm")
        })
        .map(|(id, action)| (id.to_owned(), action.to_owned()));
    if rest.is_empty() && answered.is_none() {
        if method != Method::GET {
            return no_route(&method, &path);
        }
        if !viewer {
            return refuse(
                403,
                "extension_login_desktop_only",
                "only the OpenMausBot desktop app sees MausBot sign-ins",
            );
        }
        return answer(200, json!({ "requests": login.waiting_wire() }));
    }
    let Some((id, action)) = answered else {
        return no_route(&method, &path);
    };
    if method != Method::POST {
        return no_route(&method, &path);
    }
    let allowed_here = if action == "deny" { viewer } else { main };
    if !allowed_here {
        return refuse(
            403,
            "extension_login_desktop_only",
            "only the OpenMausBot desktop app allows or denies MausBot",
        );
    }
    login.answer(&id, &action, request).await
}

impl Login {
    fn changed(&self) {
        if let Some(workspace) = &self.workspace {
            let mut state = workspace.state.lock().expect("workspace lock");
            workspace.publish_frame(&mut state, "extension-login", json!({}));
        }
    }

    fn prune(&self, book: &mut Book, sessions: Option<&Arc<StandaloneAuth>>) {
        let now = (self.now)();
        let mut keep = Vec::new();
        let mut changed = false;
        for mut request in std::mem::take(&mut book.requests) {
            let uncollected = request.state == State_::Allowed
                && now.saturating_sub(request.answered_at) > UNCOLLECTED_MS;
            if uncollected
                && let (Some(sessions), Some(session)) = (sessions, &request.session)
                && let Some(id) = session["id"].as_str()
            {
                let _ = sessions.revoke_link(id);
            }
            if request.state == State_::Waiting && !request.lapsed && now >= request.expires_at {
                request.lapsed = true;
                changed = true;
            }
            if uncollected
                || (request.state != State_::Allowed && now >= request.expires_at + EXPIRED_KEPT_MS)
            {
                continue;
            }
            keep.push(request);
        }
        book.requests = keep;
        if changed {
            self.changed();
        }
    }

    fn waiting_ids(&self, book: &mut Book) -> Vec<usize> {
        let sessions = self.desktop.session_authority();
        self.prune(book, sessions.as_ref());
        let now = (self.now)();
        let mut found: Vec<usize> = (0..book.requests.len())
            .filter(|&index| {
                book.requests[index].state == State_::Waiting
                    && now < book.requests[index].expires_at
            })
            .collect();
        found.sort_by_key(|&index| book.requests[index].created_at);
        found
    }

    fn waiting_wire(&self) -> Vec<Value> {
        let mut book = self
            .book
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.waiting_ids(&mut book)
            .into_iter()
            .map(|index| book.requests[index].wire())
            .collect()
    }

    fn open(
        &self,
        book: &mut Book,
        installation: String,
        challenge: &str,
        grant_challenge: String,
        names: Option<(String, String)>,
        places: Option<Vec<String>>,
        source: String,
    ) -> Option<usize> {
        let now = (self.now)();
        let mut id = [0u8; 18];
        getrandom::fill(&mut id).ok()?;
        let (device_name, extension_version) = names.unwrap_or_default();
        book.requests.push(Pending {
            id: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(id),
            code: matching_code()?,
            device_name: clean_name(&device_name),
            extension_version,
            installation,
            renew: places.is_some(),
            places,
            grant_challenge,
            created_at: now,
            expires_at: now + TTL_MS,
            verifier_hash: BASE64URL_LENIENT.decode(challenge).ok()?,
            source,
            state: State_::Waiting,
            token: None,
            session: None,
            grants: Vec::new(),
            failed: Vec::new(),
            computer_id: Value::Null,
            error: None,
            answered_at: 0,
            confirmed: false,
            wrong_codes: 0,
            lapsed: false,
        });
        self.changed();
        Some(book.requests.len() - 1)
    }

    async fn start(&self, request: Request) -> Response {
        let source = request_source(&request);
        let (parts, body) = request.into_parts();
        let headers = &parts.headers;
        if !json_content(headers) {
            return refuse(
                415,
                "extension_login_bad_request",
                "send the sign-in request as JSON (content-type: application/json)",
            );
        }
        let origin = headers
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok())
            .map(str::to_lowercase);
        if !origin.is_some_and(|origin| self.origins.contains(&origin)) {
            return refuse(
                403,
                "extension_login_not_extension",
                "only MausBot, the Chrome extension, signs in here",
            );
        }
        let proxied = crate::desktop::proxied(headers);
        let host = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok());
        if proxied || !loopback_host(host) {
            return refuse(
                403,
                "extension_login_remote",
                "MausBot signs in only from the Chrome on this computer",
            );
        }
        let Some(start) = body_json(body, 4_096)
            .await
            .as_ref()
            .and_then(schema::start)
        else {
            return refuse(
                400,
                "extension_login_bad_request",
                "send pkceChallenge, pkceMethod S256, grantChallenge, installation, deviceName and extensionVersion",
            );
        };
        let mut book = self
            .book
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut cancelled = false;
        for index in self.waiting_ids(&mut book).into_iter().rev() {
            if book.requests[index].installation == start.installation
                && !book.requests[index].renew
            {
                book.requests.remove(index);
                cancelled = true;
            }
        }
        let pending = self.waiting_ids(&mut book);
        if pending.len() >= MAX_WAITING
            || pending
                .iter()
                .filter(|&&index| book.requests[index].source == source)
                .count()
                >= MAX_WAITING_PER_SOURCE
        {
            if cancelled {
                self.changed();
            }
            return refuse(
                429,
                "extension_login_too_many",
                "too many sign-ins are waiting: allow or deny them in OpenMausBot, or wait ten minutes",
            );
        }
        let Some(index) = self.open(
            &mut book,
            start.installation,
            &start.challenge,
            start.grant_challenge,
            Some((start.device_name, start.extension_version)),
            None,
            source,
        ) else {
            if cancelled {
                self.changed();
            }
            return refuse(
                500,
                "extension_login_failed",
                "the sign-in could not be started",
            );
        };
        let made = &book.requests[index];
        answer(
            201,
            json!({ "id": made.id, "code": made.code, "expiresAt": made.expires_at, "intervalMs": 1000 }),
        )
    }

    async fn collect(&self, id: String, request: Request) -> Response {
        let (parts, body) = request.into_parts();
        if !json_content(&parts.headers) {
            return refuse(
                415,
                "extension_login_bad_request",
                "send the collect as JSON (content-type: application/json)",
            );
        }
        let verifier = body_json(body, 1_024)
            .await
            .as_ref()
            .and_then(schema::collect);
        let sessions = self.desktop.session_authority();
        let mut book = self
            .book
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.prune(&mut book, sessions.as_ref());
        let found = book.requests.iter().position(|request| request.id == id);
        let gone = || {
            answer(
                404,
                json!({ "state": "gone", "code": "extension_login_gone", "error": "no such sign-in request: it ended, or was never made here" }),
            )
        };
        let Some(index) = found else {
            return gone();
        };
        let Some(verifier) = verifier else {
            return gone();
        };
        if !same(&digest(&verifier), &book.requests[index].verifier_hash) {
            return gone();
        }
        let now = (self.now)();
        let request = &book.requests[index];
        if request.state == State_::Waiting && now < request.expires_at {
            return answer(
                202,
                json!({ "state": "waiting", "expiresAt": request.expires_at }),
            );
        }
        let request = book.requests.remove(index);
        match request.state {
            State_::Waiting => answer(
                410,
                json!({ "state": "expired", "code": "extension_login_expired", "error": "the sign-in request expired before anyone allowed it" }),
            ),
            State_::Allowed => {
                let mut body = json!({
                    "state": "allowed", "computerId": request.computer_id,
                    "grants": request.grants, "failed": request.failed,
                });
                if let (Some(token), Some(session), Some(sessions)) =
                    (&request.token, &request.session, &sessions)
                {
                    body["localSession"] = json!({ "token": token, "session": session, "environment": sessions.environment() });
                }
                answer(200, body)
            }
            State_::Denied => answer(
                403,
                json!({ "state": "denied", "code": "extension_login_denied", "error": "the sign-in was denied in OpenMausBot" }),
            ),
            State_::Failed => answer(
                403,
                json!({
                    "state": "failed", "code": "extension_login_failed",
                    "error": request.error.unwrap_or_else(|| "the sign-in could not be completed".to_owned()),
                }),
            ),
        }
    }

    async fn renew(&self, request: Request) -> Response {
        let wrong = || {
            refuse(
                403,
                "extension_login_wrong_installation",
                "renew with this copy of MausBot's own session",
            )
        };
        let who = match authorize(&self.desktop, &request, false) {
            Err(response) => return response,
            Ok(Who::Session(grant)) => grant,
            Ok(_) => return wrong(),
        };
        if who.installation().is_none() && !who.is_admin() {
            return match authorize(&self.desktop, &request, true) {
                Err(response) => response,
                Ok(_) => no_route(request.method(), request.uri().path()),
            };
        }
        if !who.bearer() {
            return wrong();
        }
        let (parts, body) = request.into_parts();
        if !json_content(&parts.headers) {
            return refuse(
                415,
                "extension_login_bad_request",
                "send the renewal as JSON (content-type: application/json)",
            );
        }
        let Some(asked) = body_json(body, 4_096)
            .await
            .as_ref()
            .and_then(schema::renew)
        else {
            return refuse(
                400,
                "extension_login_bad_request",
                "send installation, places (1 to 32 place keys), pkceChallenge, pkceMethod S256 and grantChallenge",
            );
        };
        if who.installation() != Some(asked.installation.as_str()) {
            return refuse(
                403,
                "extension_login_wrong_installation",
                "this session belongs to another copy of MausBot",
            );
        }
        let _ = (asked.places, asked.challenge, asked.grant_challenge);
        refuse(
            503,
            "extension_login_desktop_away",
            "the OpenMausBot desktop app is not running",
        )
    }

    async fn answer(&self, id: &str, action: &str, request: Request) -> Response {
        let (parts, body) = request.into_parts();
        let sessions = self.desktop.session_authority();
        let gone = || refuse(404, "extension_login_gone", "that sign-in request ended");
        let found = {
            let mut book = self
                .book
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            self.waiting_ids(&mut book)
                .into_iter()
                .find(|&index| book.requests[index].id == id)
                .map(|index| (book.requests[index].renew, book.requests[index].confirmed))
        };
        let Some((renew, confirmed)) = found else {
            return gone();
        };
        if action == "confirm" {
            let typed = body_json(body, 1_024)
                .await
                .as_ref()
                .and_then(schema::confirm);
            let mut book = self
                .book
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let now = (self.now)();
            let Some(request) = book.requests.iter_mut().find(|request| {
                request.id == id && request.state == State_::Waiting && now < request.expires_at
            }) else {
                return gone();
            };
            let Some(typed) = typed.filter(|_| !request.renew) else {
                return refuse(
                    400,
                    "extension_login_bad_request",
                    "send the code MausBot shows",
                );
            };
            let normal =
                |text: &str| crate::standalone_sessions::normalize_pairing_code(text).into_bytes();
            if same(&normal(&typed), &normal(&request.code)) {
                request.confirmed = true;
                return answer(200, json!({ "ok": true }));
            }
            request.wrong_codes += 1;
            let left = MAX_CODE_TRIES.saturating_sub(request.wrong_codes);
            if left == 0 {
                request.state = State_::Denied;
                request.answered_at = now;
                self.changed();
            }
            return answer(
                403,
                json!({ "code": "extension_login_wrong_code", "error": "that isn't the code MausBot shows", "left": left }),
            );
        }
        let allowing = action == "allow";
        if allowing && !renew && !confirmed {
            return refuse(
                403,
                "extension_login_unconfirmed",
                "type the code MausBot shows first",
            );
        }
        let allow = if allowing {
            if !json_content(&parts.headers) {
                return refuse(
                    415,
                    "extension_login_bad_request",
                    "send the grants as JSON (content-type: application/json)",
                );
            }
            let Some(allow) = body_json(body, 65_536)
                .await
                .as_ref()
                .and_then(schema::allow)
            else {
                return refuse(
                    400,
                    "extension_login_bad_request",
                    &format!(
                        "send grants and failed, at most {} of each",
                        schema::MAX_GRANTS
                    ),
                );
            };
            Some(allow)
        } else {
            None
        };
        let now = (self.now)();
        let mut book = self
            .book
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(request) = book.requests.iter_mut().find(|request| {
            request.id == id && request.state == State_::Waiting && now < request.expires_at
        }) else {
            return gone();
        };
        match allow {
            None => {
                request.state = State_::Denied;
                request.answered_at = now;
            }
            Some(allow) => {
                request.grants = allow.grants;
                request.failed = allow.failed;
                request.computer_id = allow.computer_id;
                if request.renew {
                    request.state = State_::Allowed;
                    request.answered_at = now;
                } else {
                    let opened = sessions
                        .as_ref()
                        .ok_or_else(|| "sign-in is not available".to_owned())
                        .and_then(|sessions| {
                            sessions.open_extension_session(&request.installation, &request.source)
                        });
                    match opened {
                        Ok((token, session)) => {
                            request.token = Some(token);
                            request.session = Some(session);
                            request.state = State_::Allowed;
                            request.answered_at = now;
                        }
                        Err(error) => {
                            request.error = Some(error);
                            request.state = State_::Failed;
                        }
                    }
                }
            }
        }
        self.changed();
        if request.state == State_::Failed {
            let error = request
                .error
                .clone()
                .unwrap_or_else(|| "the sign-in could not be completed".to_owned());
            return refuse(403, "extension_login_failed", &error);
        }
        let state = if request.state == State_::Allowed {
            "allowed"
        } else {
            "denied"
        };
        answer(200, json!({ "ok": true, "state": state }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_loopback_host_header_counts_as_this_computer() {
        for host in [
            "localhost",
            "LOCALHOST:5173",
            "localhost.",
            " localhost:80 ",
            "127.0.0.1",
            "127.0.0.1:3000",
            "127.8.9.10:1",
            "[::1]",
            "[::1]:3000",
            "::1",
            "0:0:0:0:0:0:0:1",
        ] {
            assert!(loopback_host(Some(host)), "{host:?}");
        }
        for host in [
            "",
            "   ",
            "localhost:",
            "localhost:80x",
            "localhost:+80",
            "localhost.example.com",
            "evil.localhost",
            "127.0.0.1.nip.io",
            "128.0.0.1",
            "127.1",
            "127.000.0.1",
            "0.0.0.0",
            "10.0.0.1",
            "[::1]x",
            "[::1]:",
            "[::1",
            "[::ffff:127.0.0.1]",
            "::ffff:127.0.0.1",
            "192.168.1.2:3000",
        ] {
            assert!(!loopback_host(Some(host)), "{host:?}");
        }
        assert!(!loopback_host(None));
    }

    #[test]
    fn a_device_name_loses_controls_and_bidi_marks_and_is_cut_at_80_units() {
        assert_eq!(clean_name("  Work\u{0007} Chrome\u{202E}  "), "Work Chrome");
        assert_eq!(clean_name("\u{200E}\u{2066}\u{061C}"), "Chrome");
        assert_eq!(clean_name(""), "Chrome");
        assert_eq!(clean_name(&"a".repeat(200)), "a".repeat(80));
        let wide = format!("{}{}", "a".repeat(79), "\u{1F600}");
        assert_eq!(clean_name(&wide), "a".repeat(79));
        assert_eq!(clean_name("Zoë's Chrome"), "Zoë's Chrome");
    }

    #[test]
    fn only_a_json_content_type_is_read() {
        let with = |values: &[&str]| {
            let mut headers = HeaderMap::new();
            for value in values {
                headers.append(header::CONTENT_TYPE, value.parse().unwrap());
            }
            json_content(&headers)
        };
        assert!(with(&["application/json"]));
        assert!(with(&["Application/JSON; charset=utf-8"]));
        assert!(with(&["application/json-patch"]));
        assert!(with(&["application/json", "text/plain"]));
        assert!(!with(&[]));
        assert!(!with(&["application/jsonx"]));
        assert!(!with(&["application/json_x"]));
        assert!(!with(&["text/plain", "application/json"]));
        assert!(!with(&[" application/json"]));
    }

    #[test]
    fn a_matching_code_is_two_groups_of_four_from_the_pairing_alphabet() {
        let mut seen = BTreeSet::new();
        for _ in 0..200 {
            let code = matching_code().unwrap();
            assert_eq!(code.len(), 9, "{code}");
            assert_eq!(&code[4..5], "-");
            assert!(
                code.bytes()
                    .enumerate()
                    .all(|(at, byte)| at == 4 || ALPHABET.contains(&byte))
            );
            seen.insert(code);
        }
        assert!(seen.len() > 190);
    }

    const ORIGIN: &str = "chrome-extension://abcdefghijklmnopabcdefghijklmnop";

    fn login() -> Login {
        Login {
            desktop: Arc::new(Desktop::for_fixture_test([b'a'; 43])),
            book: Arc::default(),
            origins: Arc::new(BTreeSet::from([ORIGIN.to_owned()])),
            now: now_ms,
            workspace: None,
        }
    }

    fn start_body(installation: char) -> String {
        json!({
            "pkceChallenge": "A".repeat(43),
            "pkceMethod": "S256",
            "grantChallenge": "B".repeat(43),
            "installation": format!("mbx_{}", installation.to_string().repeat(22)),
            "deviceName": "Work Chrome",
            "extensionVersion": "0.1.195",
        })
        .to_string()
    }

    fn start_request(headers: &[(&str, &str)], body: String) -> Request {
        let mut builder = axum::http::Request::builder()
            .method(Method::POST)
            .uri(BASE);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Body::from(body)).unwrap()
    }

    async fn status_and_code(response: Response) -> (u16, Value) {
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), 1 << 16).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    const FROM_HERE: [(&str, &str); 3] = [
        ("content-type", "application/json"),
        ("origin", ORIGIN),
        ("host", "127.0.0.1:3000"),
    ];

    #[tokio::test]
    async fn pending_login_changes_publish_no_request_details() {
        let mut login = login();
        let workspace = Arc::new(Workspace::from_fixture(super::super::Fixture {
            epoch: "extension".into(),
            snapshot: Default::default(),
        }));
        login.workspace = Some(workspace.clone());
        login.now = || 100;
        let (status, _) = status_and_code(
            login
                .start(start_request(&FROM_HERE, start_body('a')))
                .await,
        )
        .await;
        assert_eq!(status, 201);
        assert_eq!(login.waiting_wire().len(), 1);
        login.now = || 100 + TTL_MS;
        assert!(login.waiting_wire().is_empty());
        assert!(login.waiting_wire().is_empty());
        let state = workspace.state.lock().unwrap();
        let frames: Vec<_> = state.replay.after(0).collect();
        assert_eq!(frames.len(), 2);
        for (at, frame) in frames.into_iter().enumerate() {
            let payload: Value = serde_json::from_str(frame.json.as_deref().unwrap()).unwrap();
            assert_eq!(payload, json!({"kind":"extension-login","seq":at + 1}));
        }
    }

    #[tokio::test]
    async fn a_start_is_refused_unless_it_is_json_from_the_listed_extension_on_this_computer() {
        let login = login();
        let cases: Vec<(Vec<(&str, &str)>, u16, &str)> = vec![
            (
                vec![("origin", ORIGIN), ("host", "127.0.0.1")],
                415,
                "extension_login_bad_request",
            ),
            (
                vec![
                    ("content-type", "text/plain"),
                    ("origin", ORIGIN),
                    ("host", "127.0.0.1"),
                ],
                415,
                "extension_login_bad_request",
            ),
            (
                vec![("content-type", "application/json"), ("host", "127.0.0.1")],
                403,
                "extension_login_not_extension",
            ),
            (
                vec![
                    ("content-type", "application/json"),
                    (
                        "origin",
                        "chrome-extension://pppppppppppppppppppppppppppppppp",
                    ),
                    ("host", "127.0.0.1"),
                ],
                403,
                "extension_login_not_extension",
            ),
            (
                vec![
                    ("content-type", "application/json"),
                    ("origin", "https://evil.example"),
                    ("host", "127.0.0.1"),
                ],
                403,
                "extension_login_not_extension",
            ),
            (
                vec![
                    ("content-type", "application/json"),
                    ("origin", ORIGIN),
                    ("host", "workspace.example.com"),
                ],
                403,
                "extension_login_remote",
            ),
            (
                vec![("content-type", "application/json"), ("origin", ORIGIN)],
                403,
                "extension_login_remote",
            ),
            (
                vec![
                    ("content-type", "application/json"),
                    ("origin", ORIGIN),
                    ("host", "127.0.0.1"),
                    ("x-forwarded-for", "203.0.113.9"),
                ],
                403,
                "extension_login_remote",
            ),
        ];
        for (headers, status, code) in cases {
            let (got, body) =
                status_and_code(login.start(start_request(&headers, start_body('a'))).await).await;
            assert_eq!(
                (got, body["code"].as_str()),
                (status, Some(code)),
                "{headers:?}"
            );
        }
        assert!(login.book.lock().unwrap().requests.is_empty());
    }

    #[tokio::test]
    async fn a_start_needs_the_whole_strict_body() {
        let login = login();
        let mut extra: Value = serde_json::from_str(&start_body('a')).unwrap();
        extra["scopes"] = json!(["admin"]);
        let mut plain: Value = serde_json::from_str(&start_body('a')).unwrap();
        plain["pkceMethod"] = json!("plain");
        let mut short: Value = serde_json::from_str(&start_body('a')).unwrap();
        short["pkceChallenge"] = json!("A".repeat(42));
        for body in [
            String::new(),
            "not json".to_owned(),
            extra.to_string(),
            plain.to_string(),
            short.to_string(),
            "x".repeat(5000),
        ] {
            let (status, answer) =
                status_and_code(login.start(start_request(&FROM_HERE, body.clone())).await).await;
            assert_eq!(
                (status, answer["code"].as_str()),
                (400, Some("extension_login_bad_request")),
                "{body:.60}"
            );
        }
        assert!(login.book.lock().unwrap().requests.is_empty());
    }

    #[tokio::test]
    async fn a_start_from_here_waits_and_one_source_may_hold_only_two() {
        let login = login();
        let (status, made) = status_and_code(
            login
                .start(start_request(&FROM_HERE, start_body('a')))
                .await,
        )
        .await;
        assert_eq!(status, 201);
        assert_eq!(made["id"].as_str().map(str::len), Some(24));
        assert_eq!(made["intervalMs"], 1000);
        let code = made["code"].as_str().unwrap().to_owned();
        let (status, again) = status_and_code(
            login
                .start(start_request(&FROM_HERE, start_body('a')))
                .await,
        )
        .await;
        assert_eq!(
            status, 201,
            "the same installation replaces its waiting request"
        );
        assert_ne!(again["id"], made["id"]);
        assert_eq!(login.book.lock().unwrap().requests.len(), 1);
        let (status, _) = status_and_code(
            login
                .start(start_request(&FROM_HERE, start_body('b')))
                .await,
        )
        .await;
        assert_eq!(status, 201);
        let (status, full) = status_and_code(
            login
                .start(start_request(&FROM_HERE, start_body('c')))
                .await,
        )
        .await;
        assert_eq!(
            (status, full["code"].as_str()),
            (429, Some("extension_login_too_many"))
        );
        assert_eq!(login.book.lock().unwrap().requests.len(), 2);
        let listed = serde_json::to_string(&login.waiting_wire()).unwrap();
        let codes: Vec<String> = login
            .book
            .lock()
            .unwrap()
            .requests
            .iter()
            .map(|request| request.code.clone())
            .collect();
        assert_eq!(codes.len(), 2);
        assert!(!codes.contains(&code), "the replaced request is gone");
        for code in codes {
            assert!(
                !listed.contains(&code),
                "the waiting list never carries a matching code"
            );
        }
    }

    #[test]
    fn digests_compare_only_when_equal() {
        assert!(same(&digest("verifier"), &digest("verifier")));
        assert!(!same(&digest("verifier"), &digest("other")));
        assert!(!same(&digest("verifier")[..31], &digest("verifier")));
        assert!(!same(b"", b"x"));
    }
}
