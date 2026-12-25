use super::admin_caller::{Caller, writer};
use super::automation::{Automation, Book};
use super::{CompanionRead, folder};
use crate::desktop::Desktop;
use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Extension;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use omb_backend::registry::{Part, read_leased_part};
use omb_backend::routines::schedule::Refused;
use omb_backend::webhooks::{
    EVENTS_FILE, Event, KEY_FILE, Keys, MAX_BODY_BYTES, Outcome, WEBHOOKS_FILE, Webhooks,
    credential,
};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};
use std::fs::File;
use std::io;
use std::sync::Arc;
use tokio::sync::Mutex;

const MAX_REQUEST_BODY: usize = 1_000_000;
const MAX_FILE: usize = 64 * 1024 * 1024;

#[derive(Clone)]
struct Ingress {
    available: bool,
    base_url: String,
    error: Option<String>,
}

impl Ingress {
    fn status(&self) -> Value {
        let mut status = Map::new();
        status.insert("available".into(), self.available.into());
        status.insert("baseUrl".into(), self.base_url.clone().into());
        if let Some(error) = &self.error {
            status.insert("error".into(), error.clone().into());
        }
        Value::Object(status)
    }
}

#[derive(Clone)]
struct Hooks {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    held: Arc<Mutex<Option<Result<Webhooks, Refused>>>>,
    automation: Arc<Automation>,
    ingress: Arc<std::sync::Mutex<Ingress>>,
}

/// The webhook routes, and the receiver on its own loopback port: `OMB_WEBHOOK_PORT`, else the next port after
/// `OMB_PORT`, as Node takes the port after its own.
pub(super) fn router(
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    automation: &Arc<Automation>,
) -> Router {
    let state = Hooks {
        desktop,
        lease,
        held: automation.hooks.clone(),
        automation: automation.clone(),
        ingress: Arc::new(std::sync::Mutex::new(Ingress {
            available: false,
            base_url: String::new(),
            error: None,
        })),
    };
    start_receiver(&state);
    Router::new()
        .route("/api/webhooks", any(serve))
        .route("/api/webhooks/{*rest}", any(serve))
        .with_state(state)
}

fn receiver_port() -> Result<u16, String> {
    let asked = std::env::var("OMB_WEBHOOK_PORT")
        .map(|raw| raw.trim().to_owned())
        .unwrap_or_default();
    if !asked.is_empty() {
        let port = omb_backend::js_data::number(&asked);
        return (port.fract() == 0.0 && (0.0..=65_535.0).contains(&port))
            .then_some(port as u16)
            .ok_or_else(|| format!("invalid OMB_WEBHOOK_PORT {asked}"));
    }
    let main = std::env::var("OMB_PORT")
        .ok()
        .and_then(|raw| raw.trim().parse::<u16>().ok())
        .filter(|port| *port > 0);
    main.and_then(|port| port.checked_add(1))
        .ok_or_else(|| "set OMB_WEBHOOK_PORT to receive webhooks".to_owned())
}

/// `advertisedWebhookBase`.
fn advertised(raw: &str) -> Result<String, String> {
    let parsed = url::Url::parse(raw)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"));
    if parsed.is_none() {
        return Err(format!(
            "webhook public base URL must be an absolute http(s) URL such as https://bots.example.com, got \"{raw}\""
        ));
    }
    Ok(raw.trim_end_matches('/').to_owned())
}

fn start_receiver(state: &Hooks) {
    let mut ingress = state.ingress.lock().expect("ingress");
    let port = match receiver_port() {
        Ok(port) => port,
        Err(error) => {
            *ingress = Ingress {
                available: false,
                base_url: "http://127.0.0.1:0".into(),
                error: Some(error),
            };
            return;
        }
    };
    let public = std::env::var("OMB_WEBHOOK_PUBLIC_URL").ok();
    let bound = public
        .as_deref()
        .map(advertised)
        .transpose()
        .and_then(|base| {
            let listener = std::net::TcpListener::bind(("127.0.0.1", port))
                .map_err(|error| error.to_string())?;
            listener
                .set_nonblocking(true)
                .map_err(|error| error.to_string())?;
            let actual = listener
                .local_addr()
                .map_err(|error| error.to_string())?
                .port();
            let listener =
                tokio::net::TcpListener::from_std(listener).map_err(|error| error.to_string())?;
            Ok((
                listener,
                base.unwrap_or_else(|| format!("http://127.0.0.1:{actual}")),
                actual,
            ))
        });
    match bound {
        Ok((listener, base_url, actual)) => {
            super::bot_api_door::set_base(&base_url);
            *ingress = Ingress {
                available: true,
                base_url,
                error: None,
            };
            eprintln!("openmausbot webhook receiver on http://127.0.0.1:{actual}");
            let app = Router::new().fallback(receive).with_state(state.clone());
            tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
        }
        Err(error) => {
            eprintln!("openmausbot webhook receiver unavailable: {error}");
            *ingress = Ingress {
                available: false,
                base_url: format!("http://127.0.0.1:{port}"),
                error: Some(error),
            };
        }
    }
}

pub(super) fn answer(status: StatusCode, body: Value) -> Response {
    (
        status,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        Json(body),
    )
        .into_response()
}

fn refused(refusal: Refused) -> Response {
    match refusal {
        Refused::Status(status, error) => answer(
            StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            json!({ "error": error }),
        ),
        Refused::Unsupported(what) => answer(
            StatusCode::NOT_IMPLEMENTED,
            json!({ "error": format!("This backend does not support webhooks with {what} yet") }),
        ),
    }
}

fn unavailable() -> Response {
    answer(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({ "error": "Webhooks could not be read or saved" }),
    )
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

pub(super) fn read_text(root: &File, name: &str) -> io::Result<Option<String>> {
    match folder::read(root, name, MAX_FILE) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) struct FileKeys<'a> {
    pub(super) root: &'a File,
    pub(super) failed: bool,
}

impl Keys for FileKeys<'_> {
    fn random(&mut self, bytes: &mut [u8]) {
        if getrandom::fill(bytes).is_err() {
            self.failed = true;
        }
    }

    fn read(&mut self) -> Option<String> {
        read_text(self.root, KEY_FILE).ok().flatten()
    }

    fn write(&mut self, text: &str) {
        if folder::write_private_atomic(self.root, KEY_FILE, ".webhook-key.", text.as_bytes())
            .is_err()
        {
            self.failed = true;
        }
    }
}

pub(super) fn present(lease: &WorkspaceLease) -> io::Result<impl Fn(&str) -> bool> {
    let bots = read_leased_part(lease, Part::Bots).map_err(|_| io::Error::other("roster"))?;
    let ids: Vec<String> = bots
        .as_array()
        .into_iter()
        .flatten()
        .filter(|bot| !omb_backend::routines::object::truthy(bot.get("home")))
        .filter_map(|bot| bot.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    Ok(move |id: &str| ids.iter().any(|bot| bot == id))
}

pub(super) fn save(root: &File, hooks: &Webhooks) -> io::Result<()> {
    match hooks.file_text() {
        Some(text) => {
            folder::write_private_atomic(root, WEBHOOKS_FILE, ".webhooks.json.", text.as_bytes())
        }
        None => Ok(()),
    }
}

async fn loaded<'a>(
    held: &'a mut tokio::sync::MutexGuard<'_, Option<Result<Webhooks, Refused>>>,
    lease: &WorkspaceLease,
) -> Result<&'a mut Webhooks, Box<Response>> {
    if held.is_none() {
        let read = (|| {
            lease.ensure_current()?;
            let root = lease.open_root()?;
            let events = read_text(&root, EVENTS_FILE)?.is_some();
            let text = read_text(&root, WEBHOOKS_FILE)?;
            Ok::<_, io::Error>(Webhooks::load(text.as_deref(), events, now_ms()))
        })();
        match read {
            Ok(state) => **held = Some(state),
            Err(_) => return Err(Box::new(unavailable())),
        }
    }
    match held.as_mut().expect("loaded") {
        Ok(hooks) => Ok(hooks),
        Err(Refused::Unsupported(what)) => Err(Box::new(refused(Refused::Unsupported(what)))),
        Err(Refused::Status(status, error)) => {
            Err(Box::new(refused(Refused::Status(*status, error.clone()))))
        }
    }
}

async fn request_json(body: Body) -> Result<Value, Box<Response>> {
    let too_large = || {
        Box::new(answer(
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({ "error": "body too large" }),
        ))
    };
    let bytes = to_bytes(body, MAX_REQUEST_BODY + 1)
        .await
        .map_err(|_| too_large())?;
    if bytes.len() > MAX_REQUEST_BODY {
        return Err(too_large());
    }
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    omb_backend::json_input::from_str::<Value>(&String::from_utf8_lossy(&bytes)).map_err(|_| {
        Box::new(answer(
            StatusCode::BAD_REQUEST,
            json!({ "error": "invalid JSON body" }),
        ))
    })
}

enum Target {
    List,
    One(String, Option<&'static str>),
    Other,
}

fn target(path: &str) -> Target {
    if path == "/api/webhooks" {
        return Target::List;
    }
    let Some(rest) = path.strip_prefix("/api/webhooks/") else {
        return Target::Other;
    };
    let (id, action) = match rest.split_once('/') {
        None => (rest, None),
        Some((id, "rotate")) => (id, Some("rotate")),
        Some((id, "test")) => (id, Some("test")),
        Some((id, "address")) => (id, Some("address")),
        Some(_) => return Target::Other,
    };
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Target::Other;
    }
    Target::One(id.to_owned(), action)
}

const PAIRED_DEVICE_WEBHOOK_FIELDS: [&str; 8] = [
    "name",
    "prompt",
    "botId",
    "runOn",
    "enabled",
    "verificationPending",
    "eventTypes",
    "maxPendingRuns",
];

/// `pairedDeviceWebhookViolation`: the first key `Object.keys` gives that the desktop's own editor does not send.
fn paired_device_violation(body: &Value) -> Option<String> {
    let Value::Object(fields) = body else {
        return Some("body".into());
    };
    fields
        .keys()
        .filter_map(|key| array_index(key).map(|index| (index, key)))
        .min()
        .map(|(_, key)| key.clone())
        .or_else(|| {
            fields
                .keys()
                .find(|key| !PAIRED_DEVICE_WEBHOOK_FIELDS.contains(&key.as_str()))
                .cloned()
        })
}

/// JavaScript lists an object's array-index keys first, in numeric order.
fn array_index(key: &str) -> Option<u32> {
    let index = key.parse::<u32>().ok()?;
    (index != u32::MAX && index.to_string() == key).then_some(index)
}

fn phone_refusal(field: &str) -> Response {
    answer(
        StatusCode::FORBIDDEN,
        json!({ "error": format!("{field} is set on your computer") }),
    )
}

fn visible(webhook: &Value, seen: &super::read_grant::Visibility) -> bool {
    let Some(bot) = webhook.get("botId").and_then(Value::as_str) else {
        return false;
    };
    seen.bot(bot)
        && match webhook.get("groupId") {
            Some(Value::String(group)) => group.is_empty() || seen.group(group),
            _ => true,
        }
}

pub(super) fn roster(lease: &WorkspaceLease) -> io::Result<Map<String, Value>> {
    let bots = read_leased_part(lease, Part::Bots).map_err(|_| io::Error::other("roster"))?;
    let groups = read_leased_part(lease, Part::Rooms).map_err(|_| io::Error::other("rooms"))?;
    Ok(Map::from_iter([
        ("bots".to_owned(), bots),
        ("groups".to_owned(), groups),
    ]))
}

async fn serve(
    State(state): State<Hooks>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    body: Body,
) -> Response {
    let path = uri.path().to_owned();
    let target = target(&path);
    let reading = method == Method::GET && matches!(target, Target::List);
    let caller = if reading {
        super::workspace_grant(&state.desktop, &headers, false, companion).map(Caller::Reader)
    } else {
        writer(&state.desktop, &headers, &companion)
    };
    let caller = match caller {
        Ok(caller) => caller,
        Err(refusal) => return *refusal,
    };
    if caller.phone() && method == Method::GET && matches!(target, Target::One(_, Some("address")))
    {
        return answer(
            StatusCode::FORBIDDEN,
            json!({ "error": "webhooks are set up on your computer" }),
        );
    }
    let response = handle(&state, &caller, method, &path, target, body).await;
    caller.respond(response)
}

async fn handle(
    state: &Hooks,
    caller: &Caller,
    method: Method,
    path: &str,
    target: Target,
    body: Body,
) -> Response {
    let phone = caller.phone();
    let no_route = || {
        answer(
            StatusCode::NOT_FOUND,
            json!({ "error": format!("no route: {method} {path}") }),
        )
    };
    let missing = || answer(StatusCode::NOT_FOUND, json!({ "error": "no such webhook" }));
    let ingress = state.ingress.lock().expect("ingress").clone();
    let with_credential = |webhook: Value, secret: &str| {
        let endpoint = Webhooks::endpoint_of(&webhook);
        json!({ "webhook": webhook, "ingress": ingress.status(), "credential": credential(&ingress.base_url, &endpoint, secret) })
    };
    let mut held = state.held.lock().await;
    let mut store = state.automation.routines.lock().await;
    let lease = state.lease.lock().await;
    super::automation::drop_stale(&state.automation.hooks_seen, &mut held);
    let hooks = match loaded(&mut held, &lease).await {
        Ok(hooks) => hooks,
        Err(response) => return *response,
    };
    let Ok(root) = lease.open_root() else {
        return unavailable();
    };
    let now = now_ms();
    match (&method, target) {
        (&Method::GET, Target::List) => {
            let mut webhooks = hooks.list();
            let mut attempts = hooks.attempts();
            if let Caller::Reader(grant) = caller
                && grant.member()
            {
                let Ok(projection) = roster(&lease) else {
                    return unavailable();
                };
                let seen = grant.visibility(&projection);
                webhooks.retain(|webhook| visible(webhook, &seen));
                attempts.retain(|attempt| {
                    webhooks.iter().any(|webhook| {
                        webhook
                            .get("id")
                            .is_some_and(|id| *id == attempt["webhookId"])
                    })
                });
            }
            answer(
                StatusCode::OK,
                json!({ "webhooks": webhooks, "attempts": attempts, "ingress": ingress.status() }),
            )
        }
        (&Method::POST, Target::List) => {
            let body = match request_json(body).await {
                Ok(body) => body,
                Err(response) => return *response,
            };
            if phone && let Some(field) = paired_device_violation(&body) {
                return phone_refusal(&field);
            }
            let Ok(present) = present(&lease) else {
                return unavailable();
            };
            let mut keys = FileKeys {
                root: &root,
                failed: false,
            };
            let created = match hooks.create(&body, now, &present, &mut keys) {
                Ok(created) => created,
                Err(refusal) => return refused(refusal),
            };
            if keys.failed || save(&root, hooks).is_err() {
                return unavailable();
            }
            answer(
                StatusCode::CREATED,
                with_credential(created.webhook, &created.secret),
            )
        }
        (&Method::POST, Target::One(id, Some("test"))) => {
            if let Err(response) = request_json(body).await {
                return *response;
            }
            let Ok(present) = present(&lease) else {
                return unavailable();
            };
            let mut keys = FileKeys {
                root: &root,
                failed: false,
            };
            let book = book(&state.automation, &mut store, &lease, now);
            let tested = book.and_then(|book| hooks.test(&id, now, &present, &book, &mut keys));
            match tested {
                Ok(None) => missing(),
                Ok(Some(outcome)) => {
                    match run_of(
                        &state.automation,
                        &mut store,
                        &lease,
                        hooks,
                        &root,
                        outcome,
                        &mut keys,
                    ) {
                        Ok(receipt) => answer(StatusCode::ACCEPTED, Value::Object(receipt)),
                        Err(refusal) => refused(refusal),
                    }
                }
                Err(refusal) => refused(refusal),
            }
        }
        (&Method::POST, Target::One(id, Some("rotate"))) => {
            let mut keys = FileKeys {
                root: &root,
                failed: false,
            };
            match hooks.rotate(&id, now, &mut keys) {
                Ok(None) => missing(),
                Ok(Some(rotated)) => {
                    if keys.failed || save(&root, hooks).is_err() {
                        return unavailable();
                    }
                    answer(
                        StatusCode::OK,
                        with_credential(rotated.webhook, &rotated.secret),
                    )
                }
                Err(refusal) => refused(refusal),
            }
        }
        (&Method::GET, Target::One(id, Some("address"))) => {
            let key = read_text(&root, KEY_FILE).ok().flatten();
            match hooks.current(&id, key) {
                None => missing(),
                Some((_, None)) => answer(
                    StatusCode::NOT_FOUND,
                    json!({ "error": "this address was made before addresses were kept", "kept": false }),
                ),
                Some((webhook, Some(secret))) => {
                    answer(StatusCode::OK, with_credential(webhook, &secret))
                }
            }
        }
        (&Method::PATCH, Target::One(id, None)) => {
            let body = match request_json(body).await {
                Ok(body) => body,
                Err(response) => return *response,
            };
            if phone && let Some(field) = paired_device_violation(&body) {
                return phone_refusal(&field);
            }
            let Ok(present) = present(&lease) else {
                return unavailable();
            };
            match hooks.update(&id, &body, now, &present) {
                Ok(None) => missing(),
                Ok(Some(webhook)) => {
                    if save(&root, hooks).is_err() {
                        return unavailable();
                    }
                    answer(StatusCode::OK, json!({ "webhook": webhook }))
                }
                Err(refusal) => refused(refusal),
            }
        }
        (&Method::DELETE, Target::One(id, None)) => match hooks.remove(&id, now) {
            Ok(false) => missing(),
            Ok(true) => {
                if save(&root, hooks).is_err() {
                    return unavailable();
                }
                answer(StatusCode::OK, json!({ "ok": true }))
            }
            Err(refusal) => refused(refusal),
        },
        _ => no_route(),
    }
}

/// Node's `header`: the request's value, repeated headers joined as Node joins them.
fn header_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let values: Vec<String> = headers
        .get_all(name)
        .iter()
        .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
        .collect();
    (!values.is_empty()).then(|| values.join(", "))
}

fn first_header(headers: &HeaderMap, names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|name| header_value(headers, name))
        .map(|value| omb_backend::js_data::trim(&value).to_owned())
        .filter(|value| !value.is_empty())
}

/// `decodeURIComponent`, None where it throws.
fn decode_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let hex = text.get(at + 1..at + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(out).ok()
}

pub(super) fn bearer(headers: &HeaderMap) -> String {
    let authorization = header_value(headers, "authorization").unwrap_or_default();
    let found = authorization
        .get(..6)
        .filter(|word| word.eq_ignore_ascii_case("bearer"))
        .and_then(|_| authorization.get(6..))
        .filter(|rest| rest.starts_with(|c: char| omb_backend::js_data::is_whitespace(c)))
        .map(|rest| omb_backend::js_data::trim(rest).to_owned())
        .filter(|secret| !secret.is_empty());
    found
        .or_else(|| {
            header_value(headers, "x-openmaus-secret")
                .map(|value| omb_backend::js_data::trim(&value).to_owned())
        })
        .unwrap_or_default()
}

fn payload_of(raw: &str, content_type: &str) -> Result<Value, Refused> {
    if raw.is_empty() {
        return Ok(json!({}));
    }
    if content_type.contains("application/json") || content_type.contains("+json") {
        let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
        return omb_backend::json_input::from_str::<Value>(text)
            .map_err(|_| Refused::Status(400, "Invalid JSON webhook body".into()));
    }
    if content_type.contains("application/x-www-form-urlencoded") {
        let mut form = Map::new();
        for (key, value) in url::form_urlencoded::parse(raw.as_bytes()) {
            form.insert(key.into_owned(), value.into_owned().into());
        }
        return Ok(Value::Object(form));
    }
    Ok(raw.into())
}

async fn receive(
    State(state): State<Hooks>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let path = uri.path().to_owned();
    if method == Method::GET && path == "/health" {
        return answer(
            StatusCode::OK,
            json!({ "app": "openmausbot-webhooks", "ready": true }),
        );
    }
    if super::bot_api_door::wanted(&path) {
        return super::bot_api_door::serve(&state.lease, &method, &uri, &headers, body).await;
    }
    let Some(rest) = path.strip_prefix("/hooks/wh_") else {
        return answer(
            StatusCode::NOT_FOUND,
            json!({ "error": "Unknown webhook endpoint" }),
        );
    };
    let (tail, segment) = match rest.split_once('/') {
        Some((tail, segment)) if !segment.is_empty() && !segment.contains('/') => {
            (tail, Some(segment.to_owned()))
        }
        None => (rest, None),
        _ => {
            return answer(
                StatusCode::NOT_FOUND,
                json!({ "error": "Unknown webhook endpoint" }),
            );
        }
    };
    if tail.is_empty()
        || !tail
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return answer(
            StatusCode::NOT_FOUND,
            json!({ "error": "Unknown webhook endpoint" }),
        );
    }
    let endpoint = format!("wh_{tail}");
    if method != Method::POST {
        return answer(
            StatusCode::METHOD_NOT_ALLOWED,
            json!({ "error": "Webhooks accept POST requests" }),
        );
    }
    let github = segment.as_deref() == Some("github");
    let mut event = Event {
        user_agent: header_value(&headers, "user-agent"),
        payload: None,
        content_type: header_value(&headers, "content-type"),
        event_name: if github {
            header_value(&headers, "x-github-event")
                .map(|v| omb_backend::js_data::trim(&v).to_owned())
        } else {
            first_header(
                &headers,
                &[
                    "x-github-event",
                    "x-webhook-event",
                    "x-event-type",
                    "ce-type",
                ],
            )
        },
        delivery_id: if github {
            header_value(&headers, "x-github-delivery")
                .map(|v| omb_backend::js_data::trim(&v).to_owned())
        } else {
            first_header(
                &headers,
                &[
                    "idempotency-key",
                    "x-webhook-id",
                    "x-github-delivery",
                    "webhook-id",
                ],
            )
        },
    };
    let mut held = state.held.lock().await;
    let mut store = state.automation.routines.lock().await;
    let lease = state.lease.lock().await;
    super::automation::drop_stale(&state.automation.hooks_seen, &mut held);
    let hooks = match loaded(&mut held, &lease).await {
        Ok(hooks) => hooks,
        Err(response) => return *response,
    };
    let Ok(root) = lease.open_root() else {
        return unavailable();
    };
    let now = now_ms();
    let mut keys = FileKeys {
        root: &root,
        failed: false,
    };
    let too_large = || Refused::Status(413, "Webhook body is too large".into());
    let mut raw: Option<Vec<u8>> = None;
    let mut secret = String::new();
    let mut gone = false;
    let mut body = Some(body);
    if github {
        let signature = header_value(&headers, "x-hub-signature-256");
        let valid = signature.as_deref().is_some_and(|s| {
            s.len() == 71
                && s.starts_with("sha256=")
                && s[7..]
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        });
        if event.delivery_id.as_deref().is_some_and(|d| !d.is_empty())
            && event.event_name.as_deref().is_some_and(|e| !e.is_empty())
            && valid
        {
            let bytes = match to_bytes(body.take().expect("body"), MAX_BODY_BYTES + 1).await {
                Ok(bytes) if bytes.len() <= MAX_BODY_BYTES => bytes.to_vec(),
                _ => return refused(too_large()),
            };
            let key = read_text(&root, KEY_FILE).ok().flatten();
            match hooks.github_secret(&endpoint, signature.as_deref().unwrap_or(""), &bytes, key) {
                Some(Ok(found)) => secret = found,
                Some(Err(())) => gone = true,
                None => {}
            }
            raw = Some(bytes);
        }
    } else {
        secret = segment
            .as_deref()
            .and_then(decode_component)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| bearer(&headers));
    }
    if !hooks.authorize(&endpoint, &secret) {
        if !github || gone {
            hooks.record_unauthorized(&endpoint, &event, gone, now, &mut keys);
        }
        return answer(
            StatusCode::UNAUTHORIZED,
            json!({ "error": "Invalid webhook URL or secret" }),
        );
    }
    let raw = match raw {
        Some(raw) => raw,
        None => match to_bytes(body.take().expect("body"), MAX_BODY_BYTES + 1).await {
            Ok(bytes) if bytes.len() <= MAX_BODY_BYTES => bytes.to_vec(),
            _ => {
                hooks.record_rejected(
                    &endpoint,
                    413,
                    "Webhook body is too large",
                    &event,
                    now,
                    &mut keys,
                );
                let _ = save(&root, hooks);
                return refused(too_large());
            }
        },
    };
    let content_type = match header_value(&headers, "content-type") {
        Some(value) => {
            omb_backend::js_data::trim(value.split(';').next().unwrap_or("")).to_lowercase()
        }
        None => "text/plain".to_owned(),
    };
    let payload = match payload_of(&String::from_utf8_lossy(&raw), &content_type) {
        Ok(payload) => payload,
        Err(Refused::Status(status, message)) => {
            hooks.record_rejected(&endpoint, status, &message, &event, now, &mut keys);
            let _ = save(&root, hooks);
            return refused(Refused::Status(status, message));
        }
        Err(other) => return refused(other),
    };
    event.payload = Some(payload);
    event.content_type = Some(content_type);
    let Ok(present) = present(&lease) else {
        return unavailable();
    };
    let received = book(&state.automation, &mut store, &lease, now)
        .and_then(|book| hooks.receive(&endpoint, &event, now, &present, &book, &mut keys));
    let result = match received {
        Ok(outcome) => run_of(
            &state.automation,
            &mut store,
            &lease,
            hooks,
            &root,
            outcome,
            &mut keys,
        ),
        Err(refusal) => Err(refusal),
    };
    if !matches!(result, Err(Refused::Unsupported(_))) && save(&root, hooks).is_err() {
        return unavailable();
    }
    match result {
        Ok(receipt) => {
            let mut body = Map::new();
            body.insert("accepted".into(), true.into());
            body.extend(receipt);
            answer(StatusCode::ACCEPTED, Value::Object(body))
        }
        Err(refusal) => refused(refusal),
    }
}

const NOT_ENABLED: &str = "a delivery that starts a bot's turn, which needs OMB_CLAUDE_DISPATCH=1";

/// The run book of `routines.json`; none while turns are off, so a delivery that clears its checks is refused.
fn book<'a>(
    automation: &Automation,
    store: &'a mut Option<Result<omb_backend::routines::store::Routines, Refused>>,
    lease: &WorkspaceLease,
    now: f64,
) -> Result<Book<'a>, Refused> {
    if !automation.enabled() {
        return Ok(Book(None, now));
    }
    let routines = super::routines::ensure(store, lease, automation, now)
        .map_err(|_| Refused::Status(500, "routines.json could not be read".into()))??;
    Ok(Book(Some(&*routines), now))
}

/// A delivery that cleared every check becomes a queued run, and the receipt is written with it.
fn run_of(
    automation: &Arc<Automation>,
    store: &mut Option<Result<omb_backend::routines::store::Routines, Refused>>,
    lease: &WorkspaceLease,
    hooks: &mut Webhooks,
    root: &File,
    outcome: Outcome,
    keys: &mut FileKeys<'_>,
) -> Result<Map<String, Value>, Refused> {
    let pending = match outcome {
        Outcome::Done(receipt) => return Ok(receipt),
        Outcome::Run(pending) => pending,
    };
    if !automation.enabled() {
        return Err(Refused::Unsupported(NOT_ENABLED));
    }
    let now = pending.now;
    match automation.admit(store, lease, &pending) {
        Ok(run) => {
            let receipt = hooks.accepted(&pending, &run, now, keys);
            if keys.failed || save(root, hooks).is_err() {
                return Err(Refused::Status(
                    500,
                    "webhooks.json could not be saved".into(),
                ));
            }
            automation.kick();
            Ok(receipt)
        }
        Err(refusal) => {
            if let Refused::Status(status, message) = &refusal {
                hooks.run_refused(&pending, (*status, message), now, keys);
            }
            Err(refusal)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_phone_sends_only_the_desktop_editor_s_fields() {
        let ok = json!({ "name": "n", "prompt": "p", "botId": "b", "runOn": "maus", "enabled": true,
            "verificationPending": false, "eventTypes": [], "maxPendingRuns": 1 });
        assert_eq!(paired_device_violation(&ok), None);
        assert_eq!(paired_device_violation(&json!({})), None);
        for body in [json!([]), json!(null), json!("x"), json!(5)] {
            assert_eq!(paired_device_violation(&body).as_deref(), Some("body"));
        }
        assert_eq!(
            paired_device_violation(&json!({ "name": "n", "payloadFilter": {}, "groupId": "g" }))
                .as_deref(),
            Some("payloadFilter")
        );
        assert_eq!(
            paired_device_violation(&json!({ "delivery": "post", "10": 1, "2": 1 })).as_deref(),
            Some("2")
        );
        assert_eq!(
            paired_device_violation(&json!({ "4294967295": 1, "x": 1 })).as_deref(),
            Some("4294967295")
        );
        assert_eq!(
            paired_device_violation(&json!({ "01": 1 })).as_deref(),
            Some("01")
        );
    }
}
