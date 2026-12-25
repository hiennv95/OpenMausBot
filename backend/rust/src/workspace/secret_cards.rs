//! `/api/bots/<bot>/secret-cards/<message>/(saved|use|save|provide|provided|resume|dismiss)` as pinned Node serves
//! them on a personal computer, up to the point where a bot's paused turn or a phone's sealed value is needed.
//!
//! Security invariant: no answer, log line or error text carries a value typed into a card, and this module never
//! writes the Vault or a card: every step that would keep a value or settle a card answers a Gap first.
use super::{CompanionRead, folder};
use crate::desktop::Desktop;
use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
#[cfg(feature = "companion-direct")]
use omb_backend::companion::direct::origin::CompanionDevice;
use omb_backend::js_data;
use omb_backend::memory::store::locale_compare;
use omb_backend::registry::{Part, ReadError, read_leased_part};
use omb_backend::template_privacy::redact_credentials;
use omb_backend::vault::store::{TEAM_READER, Vault, VaultFiles};
use omb_backend::vault::{
    Bots, SECRET_VALUE_MAX_BYTES, Secret, VAULT_VALUE_BODY_MAX_BYTES, VAULT_VALUE_MAX_BYTES,
    name_key,
};
use omb_backend::workspace_lease::WorkspaceLease;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io;
use std::sync::Arc;
use tokio::sync::Mutex;

const MAX_FILE: usize = 64 * 1024 * 1024;
const SMALL_BODY: usize = 16_384;
const DEFAULT_BODY: usize = 1_000_000;
const CUSTOM_SECRET_TARGET: &str = "customSecret";
const CHOICES_MAX: usize = 5;
const JSON_ONLY: &str = "content-type must be application/json";
const UNREADABLE: &str = "The conversation could not be read";

/// `CREDENTIAL_TARGETS` in pinned `packages/phone-protocol/src/credential-request.ts`.
const CREDENTIAL_TARGETS: [&str; 20] = [
    "xaiApiKey",
    "boxToken",
    "opencodeGoApiKey",
    "ttsKey",
    "geminiTtsKey",
    "fishAudioKey",
    "openaiImageApiKey",
    "onePasswordToken",
    "composioApiKey",
    "openaiApiKey",
    "anthropicApiKey",
    "openrouterApiKey",
    "mistralApiKey",
    "minimaxApiKey",
    "cerebrasApiKey",
    "groqApiKey",
    "greenferenceApiKey",
    "modelgoApiKey",
    "metaApiKey",
    "deepseekApiKey",
];

const PROVIDER_TARGETS: [&str; 11] = [
    "openaiApiKey",
    "anthropicApiKey",
    "openrouterApiKey",
    "mistralApiKey",
    "minimaxApiKey",
    "cerebrasApiKey",
    "groqApiKey",
    "greenferenceApiKey",
    "modelgoApiKey",
    "metaApiKey",
    "deepseekApiKey",
];

/// `KIND_WORDS` in pinned `server/vault/choices.ts`.
const KIND_WORDS: [&str; 25] = [
    "a",
    "an",
    "the",
    "my",
    "of",
    "for",
    "to",
    "and",
    "api",
    "key",
    "keys",
    "token",
    "tokens",
    "secret",
    "secrets",
    "password",
    "passwords",
    "access",
    "value",
    "id",
    "auth",
    "app",
    "live",
    "test",
    "prod",
];

mod gaps {
    pub const RESUME: &str =
        "This backend does not resume a bot's paused turn from a secret card yet";
    pub const HAND_OVER: &str =
        "This backend does not keep a secret from a card or hand it to a bot yet";
    pub const EMAIL: &str = "This backend does not connect a mailbox from a secret card yet";
    pub const PHONE: &str = "This backend does not open a secret sealed by a phone yet";
    pub const NAMED: &str =
        "This backend does not check a key saved in Settings for a secret card yet";
    pub const LINKED: &str = "This backend does not read 1Password or Bitwarden yet";
}

mod phone {
    pub const NOT_PAIRED: &str = "Secure phone entry must come from a paired phone";
    pub const UNVERIFIED: &str = "This paired phone could not be verified";
    pub const INVALID: &str = "The encrypted credential request is invalid";
    pub const MISSING: &str = "No such credential request";
    pub const DISMISSED: &str = "This credential request was dismissed";
    pub const SUPERSEDED: &str = "This credential request was superseded by a newer one";
    pub const ONE_PASSWORD: &str = "Paste the 1Password token in OpenMausBot on your computer, or in My Cloud: a phone cannot save it yet.";
    pub const PROVIDER: &str = "Paste this key in OpenMausBot on your computer, or in My Cloud: a phone cannot save it yet.";
    pub const NOT_THIS_REQUEST: &str = "This encrypted credential does not belong to this request";
    pub const METADATA: &str = "The credential request metadata is invalid";
    pub const OTHER_SUBMISSION: &str =
        "This credential request was already completed by another submission";
}

/// The English line of each `serverError.secret.*` key pinned Node answers here.
fn user_text(key: &str) -> &'static str {
    match key {
        "missing" => "no such credential request",
        "settingsCard" => "this card saves a key in Settings",
        "declined" => "this request was declined",
        "replaced" => "this request was replaced by a newer one",
        "taskStopped" => "this request stopped with its task",
        "alreadySaved" => "this secret was already saved",
        "valueSize" => "Enter the secret: up to {bytes} bytes.",
        "unavailableLower" => "this credential request is no longer available",
        "credentialDismissed" => "this credential request was dismissed",
        "credentialSuperseded" => "this credential request was superseded by a newer one",
        "notSavedYet" => "{label} was not saved yet",
        "notReadyToResume" => "this credential request is not ready to resume",
        "noLongerConfigured" => "{label} is no longer configured",
        "mailboxAlreadyConnected" => "this mailbox was already connected",
        "emailAndPassword" => "Enter your email address and its password.",
        "emailUnavailable" => "Email can't be connected here.",
        _ => unreachable!("unknown secret card error key"),
    }
}

#[derive(Clone)]
struct SecretCards {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
}

pub(super) fn router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    Router::new()
        .route("/api/bots/{id}/secret-cards/{message}/{action}", any(serve))
        .with_state(SecretCards { desktop, lease })
}

/// Opens the Vault for reading only: a write fails, so no path here can replace a saved value.
struct ReadOnlyRoot<'a>(&'a File);

impl VaultFiles for ReadOnlyRoot<'_> {
    fn read(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        match folder::read(self.0, name, MAX_FILE) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn exists(&self, name: &str) -> bool {
        rustix::fs::statat(self.0, name, rustix::fs::AtFlags::empty()).is_ok()
    }

    fn write(&self, _name: &str, _bytes: &[u8]) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "secret cards never write the Vault",
        ))
    }
}

fn answer(status: StatusCode, body: Value) -> Response {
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

fn error(status: StatusCode, text: &str) -> Response {
    answer(status, json!({ "error": text }))
}

fn gap(text: &str) -> Response {
    error(StatusCode::NOT_IMPLEMENTED, text)
}

/// `userError("serverError.secret.<key>", params)`. Security invariant: a text parameter is redacted as pinned Node's
/// `redactParams` does before it reaches the answer.
fn user_error(status: StatusCode, key: &str, params: Option<Value>) -> Response {
    let params = params.map(|params| match params {
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(name, value)| match value {
                    Value::String(text) => (name, Value::String(redact_credentials(&text, &[]))),
                    other => (name, other),
                })
                .collect(),
        ),
        other => other,
    });
    let mut text = user_text(key).to_owned();
    if let Some(Value::Object(fields)) = &params {
        for (name, value) in fields {
            let shown = match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            text = text.replace(&format!("{{{name}}}"), &shown);
        }
    }
    let mut body = json!({ "error": text, "errorKey": format!("serverError.secret.{key}") });
    if let Some(params) = params {
        body["errorParams"] = params;
    }
    answer(status, body)
}

fn no_route(method: &Method, path: &str) -> Response {
    error(StatusCode::NOT_FOUND, &format!("no route: {method} {path}"))
}

/// Node's `readBody`: 413 past the limit, 400 for text that is not JSON, `{}` for an empty body.
async fn read_body(body: Body, limit: usize) -> Result<Value, Box<Response>> {
    let too_large = || error(StatusCode::PAYLOAD_TOO_LARGE, "body too large");
    let bytes = to_bytes(body, limit + 1).await.map_err(|_| too_large())?;
    if bytes.len() > limit {
        return Err(too_large().into());
    }
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    omb_backend::json_input::from_str::<Value>(&String::from_utf8_lossy(&bytes))
        .map_err(|_| error(StatusCode::BAD_REQUEST, "invalid JSON body").into())
}

fn media_type(headers: &HeaderMap) -> String {
    headers
        .get(header::CONTENT_TYPE)
        .map(|value| String::from_utf8_lossy(value.as_bytes()).to_lowercase())
        .unwrap_or_default()
}

fn is_json(headers: &HeaderMap) -> bool {
    media_type(headers)
        .split(';')
        .next()
        .is_some_and(|kind| js_data::trim(kind) == "application/json")
}

/// `[\w-]+` as the route's pattern reads it.
fn segment(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `/^[\w-]{1,128}$/`.
fn route_id(text: &str) -> bool {
    text.len() <= 128 && segment(text)
}

/// `/^[A-Za-z][A-Za-z0-9]{0,63}$/`.
fn target_id(text: &str) -> bool {
    let bytes = text.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_alphabetic()
        && bytes.iter().all(u8::is_ascii_alphanumeric)
}

/// `/^[A-Za-z0-9_-]{min,max}$/`.
fn base64url(text: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&text.len()) && segment(text)
}

fn credential_target(target: &str) -> bool {
    CREDENTIAL_TARGETS.contains(&target)
}

/// JavaScript's `String(value)` for a JSON value.
fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    js_string(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// `String(value ?? "")`.
fn js_string_or_empty(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(value) => js_string(value),
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Settle {
    Provided,
    Resume,
    Dismiss,
}

/// The phone's sealed envelope (`phoneSecretEnvelopeSchema`); the ciphertext stays sealed to the desktop's key.
struct Envelope {
    thread: String,
    key_id: String,
    device: String,
    target: String,
    request_key: String,
    encapsulated_key: String,
    ciphertext: String,
}

impl Envelope {
    const FIELDS: [&'static str; 8] = [
        "version",
        "threadId",
        "keyId",
        "deviceId",
        "target",
        "requestKey",
        "encapsulatedKey",
        "ciphertext",
    ];

    fn parse(body: &Value) -> Option<Self> {
        let fields = body.as_object()?;
        if fields
            .keys()
            .any(|key| !Self::FIELDS.contains(&key.as_str()))
        {
            return None;
        }
        if fields.get("version")?.as_f64()? != 1.0 {
            return None;
        }
        let text = |name: &str, valid: &dyn Fn(&str) -> bool| {
            fields
                .get(name)?
                .as_str()
                .filter(|text| valid(text))
                .map(str::to_owned)
        };
        Some(Self {
            thread: text("threadId", &route_id)?,
            key_id: text("keyId", &|t: &str| base64url(t, 22, 22))?,
            device: text("deviceId", &route_id)?,
            target: text("target", &target_id)?,
            request_key: text("requestKey", &route_id)?,
            encapsulated_key: text("encapsulatedKey", &|t: &str| base64url(t, 87, 87))?,
            ciphertext: text("ciphertext", &|t: &str| base64url(t, 23, 5483))?,
        })
    }

    /// `phoneSecretOperationId`: the envelope's identity, bound to the card it answers.
    fn operation_id(&self, bot: &str, message: &str) -> Option<String> {
        let fields: [&str; 8] = [
            "openmausbot-phone-credential-v1",
            &self.key_id,
            &self.device,
            bot,
            &self.thread,
            message,
            &self.target,
            &self.request_key,
        ];
        if !base64url(&self.key_id, 22, 22)
            || !fields[2..6].iter().all(|value| route_id(value))
            || !target_id(&self.target)
            || !route_id(&self.request_key)
        {
            return None;
        }
        let mut hash = Sha256::new();
        hash.update(fields.join("\n").as_bytes());
        hash.update(b"\x00");
        hash.update(b"1");
        hash.update(b"\n");
        hash.update(self.encapsulated_key.as_bytes());
        hash.update(b"\n");
        hash.update(self.ciphertext.as_bytes());
        Some(URL_SAFE_NO_PAD.encode(hash.finalize()))
    }
}

enum Asked {
    Saved {
        thread: String,
    },
    Use {
        thread: String,
        item: Option<Value>,
    },
    Save {
        thread: String,
        value: Option<Secret>,
        address: Option<String>,
    },
    Provide {
        device: String,
        envelope: Envelope,
    },
    Settle {
        thread: String,
        settle: Settle,
    },
}

struct Prepared {
    bot: String,
    message: String,
    asked: Asked,
}

struct Incoming<'a> {
    method: &'a Method,
    path: &'a str,
    query: Option<&'a str>,
    headers: &'a HeaderMap,
    companion: bool,
    device: Option<&'a str>,
}

async fn serve(
    State(state): State<SecretCards>,
    companion: Option<Extension<CompanionRead>>,
    request: Request,
) -> Response {
    #[cfg(feature = "companion-direct")]
    let device = request
        .extensions()
        .get::<CompanionDevice>()
        .map(|device| device.id().to_owned());
    #[cfg(not(feature = "companion-direct"))]
    let device: Option<String> = None;
    let (parts, body) = request.into_parts();
    let companion = companion.is_some();
    if !companion {
        let authorized = if parts.method == Method::GET {
            state.desktop.authorize_read(&parts.headers).map(|_| ())
        } else {
            state.desktop.authorize_write(&parts.headers)
        };
        if let Err(refusal) = authorized {
            return crate::protocol::refusal_response(refusal);
        }
    }
    let incoming = Incoming {
        method: &parts.method,
        path: parts.uri.path(),
        query: parts.uri.query(),
        headers: &parts.headers,
        companion,
        device: device.as_deref(),
    };
    let prepared = match prepare(&incoming, body).await {
        Ok(prepared) => prepared,
        Err(response) => return *response,
    };
    let lease = state.lease.lock().await;
    if lease.ensure_current().is_err() {
        return error(StatusCode::SERVICE_UNAVAILABLE, UNREADABLE);
    }
    let Ok(root) = lease.open_root() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, UNREADABLE);
    };
    match Cards::open(&lease, &root) {
        Ok(cards) => cards.settle(prepared),
        Err(response) => *response,
    }
}

/// The route's own checks before any card is read, in pinned Node's order.
async fn prepare(incoming: &Incoming<'_>, body: Body) -> Result<Prepared, Box<Response>> {
    let (method, path) = (incoming.method, incoming.path);
    let parts: Vec<&str> = path.split('/').collect();
    let ["", "api", "bots", bot, "secret-cards", message, action] = parts.as_slice() else {
        return Err(no_route(method, path).into());
    };
    let wanted = match *action {
        "saved" => Method::GET,
        "use" | "save" | "provide" | "provided" | "resume" | "dismiss" => Method::POST,
        _ => return Err(no_route(method, path).into()),
    };
    if !segment(bot) || !segment(message) || *method != wanted {
        return Err(no_route(method, path).into());
    }
    // A paired phone reaches only the routes pinned Companion forwards (companion/src/routes.ts).
    if incoming.companion && !matches!(*action, "provide" | "save" | "resume" | "dismiss") {
        return Err(no_route(method, path).into());
    }
    let asked = match *action {
        "saved" => Asked::Saved {
            thread: incoming
                .query
                .and_then(|query| {
                    url::form_urlencoded::parse(query.as_bytes())
                        .find(|(name, _)| name == "threadId")
                        .map(|(_, value)| value.into_owned())
                })
                .unwrap_or_default(),
        },
        "use" => {
            if !is_json(incoming.headers) {
                return Err(error(StatusCode::UNSUPPORTED_MEDIA_TYPE, JSON_ONLY).into());
            }
            let raw = read_body(body, SMALL_BODY).await?;
            let fields = raw.as_object();
            Asked::Use {
                thread: js_string_or_empty(fields.and_then(|f| f.get("threadId"))),
                item: fields.and_then(|f| f.get("itemId")).cloned(),
            }
        }
        "save" => {
            // JSON only, so a form posted from another local page cannot save one.
            if !is_json(incoming.headers) {
                return Err(error(StatusCode::UNSUPPORTED_MEDIA_TYPE, JSON_ONLY).into());
            }
            let mut raw = read_body(body, VAULT_VALUE_BODY_MAX_BYTES).await?;
            let fields = raw.as_object_mut();
            let thread = js_string_or_empty(fields.as_ref().and_then(|f| f.get("threadId")));
            let address = fields
                .as_ref()
                .and_then(|f| f.get("address"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let value = fields
                .and_then(|f| f.remove("value"))
                .and_then(|value| match value {
                    Value::String(text) => Some(Secret::new(text)),
                    _ => None,
                });
            Asked::Save {
                thread,
                value,
                address,
            }
        }
        "provide" => {
            if !incoming.companion {
                return Err(error(StatusCode::FORBIDDEN, phone::NOT_PAIRED).into());
            }
            let Some(device) = incoming.device.filter(|device| route_id(device)) else {
                return Err(error(StatusCode::UNAUTHORIZED, phone::UNVERIFIED).into());
            };
            if !media_type(incoming.headers).starts_with("application/json") {
                return Err(error(StatusCode::UNSUPPORTED_MEDIA_TYPE, JSON_ONLY).into());
            }
            let raw = read_body(body, SMALL_BODY).await?;
            let Some(envelope) = Envelope::parse(&raw).filter(|envelope| {
                credential_target(&envelope.target) || envelope.target == CUSTOM_SECRET_TARGET
            }) else {
                return Err(error(StatusCode::BAD_REQUEST, phone::INVALID).into());
            };
            Asked::Provide {
                device: device.to_owned(),
                envelope,
            }
        }
        settle => {
            let raw = read_body(body, DEFAULT_BODY).await?;
            let thread = match &raw {
                Value::Null => {
                    return Err(error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Cannot read properties of null (reading 'threadId')",
                    )
                    .into());
                }
                Value::Object(fields) => js_string_or_empty(fields.get("threadId")),
                _ => String::new(),
            };
            Asked::Settle {
                thread,
                settle: match settle {
                    "provided" => Settle::Provided,
                    "resume" => Settle::Resume,
                    _ => Settle::Dismiss,
                },
            }
        }
    };
    Ok(Prepared {
        bot: (*bot).to_owned(),
        message: (*message).to_owned(),
        asked,
    })
}

/// A secret card on the conversation's visible branch.
struct Card {
    secret: Map<String, Value>,
}

impl Card {
    fn flag(&self, name: &str) -> bool {
        truthy(self.secret.get(name))
    }

    fn is_true(&self, name: &str) -> bool {
        self.secret.get(name) == Some(&Value::Bool(true))
    }

    fn text(&self, name: &str) -> Option<&str> {
        self.secret.get(name).and_then(Value::as_str)
    }

    fn custom(&self) -> bool {
        self.text("target") == Some(CUSTOM_SECRET_TARGET)
    }

    fn saved_at(&self) -> bool {
        self.secret.contains_key("savedAt")
    }

    fn label(&self) -> Value {
        self.secret
            .get("label")
            .cloned()
            .unwrap_or_else(|| "undefined".into())
    }

    fn state(&self) -> Value {
        json!({ "provided": self.is_true("provided"), "resumed": self.is_true("resumed") })
    }

    /// `secretSaved`: a custom card holds its own mark; a named key lives in Settings, which this backend cannot read
    /// for a card yet.
    fn saved(&self) -> Result<bool, Box<Response>> {
        if self.custom() {
            Ok(self.saved_at())
        } else {
            Err(gap(gaps::NAMED).into())
        }
    }

    /// `resumeSecretCard`: a card whose turn already resumed answers at once; any other needs the paused turn.
    fn resume(&self) -> Result<(), Box<Response>> {
        if self.flag("resumed") {
            Ok(())
        } else {
            Err(gap(gaps::RESUME).into())
        }
    }

    /// `openCustomCard`: a custom card still waiting for its value, or why it can't take one. No phone submission
    /// is ever in flight here, since this backend refuses them.
    fn open_custom(&self) -> Result<(), Box<Response>> {
        if !self.custom() {
            return Err(user_error(StatusCode::BAD_REQUEST, "settingsCard", None).into());
        }
        let refused = |key| Err(user_error(StatusCode::CONFLICT, key, None).into());
        if self.flag("dismissed") {
            return refused("declined");
        }
        if self.flag("superseded") {
            return refused("replaced");
        }
        if self.flag("stopped") {
            return refused("taskStopped");
        }
        if self.flag("provided") || self.saved_at() {
            return refused("alreadySaved");
        }
        Ok(())
    }
}

struct Cards {
    bots: Vec<Value>,
    rooms: Vec<Value>,
    db: Option<Connection>,
    vault: Vault,
}

fn roster(lease: &WorkspaceLease, part: Part) -> Result<Vec<Value>, Box<Response>> {
    match read_leased_part(lease, part) {
        Ok(Value::Array(records)) => Ok(records),
        Ok(_) => Ok(Vec::new()),
        Err(ReadError::File(error)) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(_) => Err(error(StatusCode::SERVICE_UNAVAILABLE, UNREADABLE).into()),
    }
}

fn holds_thread(record: &Value, thread: &str) -> bool {
    record["threadId"] == thread
        || record["tasks"]
            .as_array()
            .is_some_and(|tasks| tasks.iter().any(|task| task["threadId"] == thread))
}

/// A message on the selected branch of a conversation this bot is in; in a room, only one the bot itself wrote.
pub(super) fn conversation_message(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    message: &str,
) -> Result<Option<Value>, Box<Response>> {
    let root = lease
        .open_root()
        .map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE, UNREADABLE))?;
    let cards = Cards::open(lease, &root)?;
    let Some(room) = cards.connector_thread(bot, thread) else {
        return Ok(None);
    };
    let row = cards
        .on_active_path(thread, message)
        .map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE, UNREADABLE))?;
    Ok(row.filter(|row| !room || row["from"]["botId"] == bot))
}

impl Cards {
    fn open(lease: &WorkspaceLease, root: &File) -> Result<Self, Box<Response>> {
        let bots = roster(lease, Part::Bots)?;
        let rooms = roster(lease, Part::Rooms)?;
        let db = super::history::open_reader(lease.directory())
            .map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE, UNREADABLE))?;
        Ok(Self {
            bots,
            rooms,
            db,
            vault: Vault::open(&ReadOnlyRoot(root)),
        })
    }

    /// `connectorThread`: whether the conversation is the bot's own (`Some(false)`) or a room it is in (`Some(true)`).
    fn connector_thread(&self, bot: &str, thread: &str) -> Option<bool> {
        let record = self.bots.iter().find(|record| record["id"] == bot)?;
        if holds_thread(record, thread) {
            return Some(false);
        }
        let room = self.rooms.iter().find(|room| holds_thread(room, thread))?;
        room["memberIds"]
            .as_array()
            .is_some_and(|members| members.iter().any(|member| member == bot))
            .then_some(true)
    }

    /// The message with this id when it is on the conversation's selected branch, as pinned Node's `activePath` reads
    /// it.
    fn on_active_path(&self, thread: &str, id: &str) -> rusqlite::Result<Option<Value>> {
        let Some(db) = &self.db else { return Ok(None) };
        let leaf: Option<String> = db
            .query_row(
                "SELECT active_leaf_id FROM thread_state WHERE thread_id = ?1",
                [thread],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten();
        let mut statement = db.prepare_cached(
            "SELECT json_type(json, '$.id'), json_extract(json, '$.id'),
                    json_type(json, '$.parentId'), json_extract(json, '$.parentId')
               FROM messages WHERE thread_id = ?1 ORDER BY rowid",
        )?;
        let mut rows = statement.query([thread])?;
        let mut links = Vec::new();
        while let Some(row) = rows.next()? {
            let text = |kind: Option<String>, at: usize| -> rusqlite::Result<Link> {
                Ok(match kind.as_deref() {
                    None => Link::Absent,
                    Some("null") => Link::Null,
                    Some("text") => Link::Text(row.get::<_, String>(at)?),
                    Some(_) => Link::Other,
                })
            };
            let id = match text(row.get(0)?, 1)? {
                Link::Text(id) => Some(id),
                _ => None,
            };
            links.push((id, text(row.get(2)?, 3)?));
        }
        if !active_path(links, leaf.as_deref()).contains(id) {
            return Ok(None);
        }
        let json: Option<String> = db
            .query_row(
                "SELECT json FROM messages WHERE thread_id = ?1 AND json_extract(json, '$.id') = ?2
                  ORDER BY rowid DESC LIMIT 1",
                [thread, id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(json.and_then(|text| omb_backend::json_input::from_str::<Value>(&text).ok()))
    }

    /// `secretMessage`: in a room only the bot that asked may answer for its card.
    fn secret_message(&self, bot: &str, thread: &str, message: &str) -> Option<Card> {
        let room = self.connector_thread(bot, thread)?;
        let row = self.on_active_path(thread, message).ok().flatten()?;
        if room && row["from"]["botId"] != bot {
            return None;
        }
        if row["kind"] != "secret" {
            return None;
        }
        let secret = row.get("secret")?.as_object()?.clone();
        Some(Card { secret })
    }

    fn linked(&self) -> bool {
        self.vault.has_one_password()
            || self.vault.has_bitwarden()
            || self.vault.has_bitwarden_secrets()
    }

    /// `savedChoices`: saved secrets whose names could fit the card, never the one by this very name the bot may
    /// already use, and never one kept to OpenMausBot's own tools for a file card. Names only.
    fn saved_choices(
        &self,
        card: &Card,
        bot: &str,
    ) -> Result<Vec<(String, String)>, Box<Response>> {
        if card.open_custom().is_err() || card.text("delivery") == Some("email") {
            return Ok(Vec::new());
        }
        if self.linked() {
            return Err(gap(gaps::LINKED).into());
        }
        let label = card.text("label").unwrap_or_default();
        let asked = name_key(label);
        let file = card.text("delivery") == Some("file");
        let saved: Vec<(String, String)> = self
            .vault
            .list_secrets(&TEAM_READER)
            .into_iter()
            .filter_map(|one| {
                let id = one["id"].as_str()?.to_owned();
                let name = one["name"].as_str()?.to_owned();
                let usable =
                    Bots::from_value(&one["bots"]).is_some_and(|bots| bots.usable_by(&[bot]));
                let fresh = !(usable && name_key(&name) == asked);
                (!(file && truthy(one.get("refOnly"))) && fresh).then_some((id, name))
            })
            .collect();
        Ok(fitting_choices(label, saved))
    }

    fn settle(&self, prepared: Prepared) -> Response {
        let Prepared {
            bot,
            message,
            asked,
        } = prepared;
        let missing = || user_error(StatusCode::NOT_FOUND, "missing", None);
        // `secretAnswerRefusal` refuses only a service-trust loopback caller on a personal computer; this desktop's
        // callers are its owner's app and the owner's paired phone, so it never refuses here.
        match asked {
            Asked::Saved { thread } => {
                let Some(card) = self.secret_message(&bot, &thread, &message) else {
                    return missing();
                };
                match self.saved_choices(&card, &bot) {
                    Ok(choices) => {
                        let choices: Vec<Value> = choices
                            .into_iter()
                            .map(|(id, name)| json!({ "id": id, "name": name }))
                            .collect();
                        answer(StatusCode::OK, json!({ "choices": choices }))
                    }
                    Err(response) => *response,
                }
            }
            Asked::Use { thread, item } => {
                let Some(card) = self.secret_message(&bot, &thread, &message) else {
                    return missing();
                };
                if let Err(response) = card.open_custom() {
                    return *response;
                }
                let choices = match self.saved_choices(&card, &bot) {
                    Ok(choices) => choices,
                    Err(response) => return *response,
                };
                let picked = item.as_ref().and_then(Value::as_str);
                if !choices.iter().any(|(id, _)| Some(id.as_str()) == picked) {
                    return user_error(StatusCode::NOT_FOUND, "unavailableLower", None);
                }
                gap(gaps::HAND_OVER)
            }
            Asked::Save {
                thread,
                value,
                address,
            } => {
                let Some(card) = self.secret_message(&bot, &thread, &message) else {
                    return missing();
                };
                if card.text("delivery") == Some("email") {
                    save_email(&card, value.as_ref(), address.as_deref())
                } else {
                    save_custom(&card, value.as_ref())
                }
            }
            Asked::Provide { device, envelope } => self.provide(&bot, &message, &device, &envelope),
            Asked::Settle { thread, settle } => {
                let Some(card) = self.secret_message(&bot, &thread, &message) else {
                    return missing();
                };
                settle_card(&card, settle)
            }
        }
    }

    /// `provideSecretFromPhone` up to opening the sealed value, which needs the desktop's phone key.
    fn provide(&self, bot: &str, message: &str, device: &str, envelope: &Envelope) -> Response {
        let refused = |status: StatusCode, text: &str| error(status, text);
        let Some(card) = self.secret_message(bot, &envelope.thread, message) else {
            return refused(StatusCode::NOT_FOUND, phone::MISSING);
        };
        if card.flag("dismissed") {
            return refused(StatusCode::CONFLICT, phone::DISMISSED);
        }
        if card.flag("superseded") {
            return refused(StatusCode::CONFLICT, phone::SUPERSEDED);
        }
        let target = card.text("target").unwrap_or_default();
        if target == "onePasswordToken" {
            return refused(StatusCode::CONFLICT, phone::ONE_PASSWORD);
        }
        if PROVIDER_TARGETS.contains(&target) {
            return refused(StatusCode::CONFLICT, phone::PROVIDER);
        }
        if envelope.device != device
            || envelope.target != target
            || Some(envelope.request_key.as_str()) != card.text("requestKey")
        {
            return refused(StatusCode::CONFLICT, phone::NOT_THIS_REQUEST);
        }
        let Some(operation) = envelope.operation_id(bot, message) else {
            return refused(StatusCode::BAD_REQUEST, phone::METADATA);
        };
        let recorded = card
            .secret
            .get("phoneOperationId")
            .filter(|id| truthy(Some(*id)));
        if recorded.is_some_and(|id| id != operation.as_str()) {
            return refused(StatusCode::CONFLICT, phone::OTHER_SUBMISSION);
        }
        if recorded.is_none() && card.flag("provided") {
            return refused(StatusCode::CONFLICT, phone::OTHER_SUBMISSION);
        }
        if recorded.is_none() {
            return gap(gaps::PHONE);
        }
        match card.saved() {
            Ok(true) => {}
            Ok(false) => {
                return refused(
                    StatusCode::CONFLICT,
                    &format!("{} is no longer configured", js_string(&card.label())),
                );
            }
            Err(response) => return *response,
        }
        if let Err(response) = card.resume() {
            return *response;
        }
        answer(StatusCode::OK, card.state())
    }
}

/// `saveCustomSecret` up to keeping the value, which hands it to the bot's paused turn.
fn save_custom(card: &Card, value: Option<&Secret>) -> Response {
    if let Err(response) = card.open_custom() {
        return *response;
    }
    let value = value.map_or("", |value| js_data::trim(value.expose()));
    if value.is_empty() || value.len() > VAULT_VALUE_MAX_BYTES {
        return user_error(
            StatusCode::BAD_REQUEST,
            "valueSize",
            Some(json!({ "bytes": VAULT_VALUE_MAX_BYTES })),
        );
    }
    gap(gaps::HAND_OVER)
}

/// `saveEmailSecret` up to connecting, which reaches the mail server.
fn save_email(card: &Card, password: Option<&Secret>, address: Option<&str>) -> Response {
    let refused = |key| user_error(StatusCode::CONFLICT, key, None);
    if card.flag("dismissed") {
        return refused("declined");
    }
    if card.flag("superseded") {
        return refused("replaced");
    }
    if card.flag("stopped") {
        return refused("taskStopped");
    }
    if card.flag("provided") || card.saved_at() {
        return refused("mailboxAlreadyConnected");
    }
    if card.flag("emailOutgoing") {
        if !card
            .text("address")
            .is_some_and(|address| !address.is_empty())
        {
            return refused("emailUnavailable");
        }
        return gap(gaps::EMAIL);
    }
    let password = password.map_or("", Secret::expose);
    let address = address
        .map(js_data::trim)
        .filter(|address| !address.is_empty())
        .or_else(|| card.text("address"))
        .unwrap_or_default();
    if address.is_empty()
        || js_data::trim(password).is_empty()
        || password.len() > SECRET_VALUE_MAX_BYTES
    {
        return user_error(StatusCode::BAD_REQUEST, "emailAndPassword", None);
    }
    gap(gaps::EMAIL)
}

/// `.../(provided|resume|dismiss)` after the card is found.
fn settle_card(card: &Card, settle: Settle) -> Response {
    let refused = |key| user_error(StatusCode::CONFLICT, key, None);
    match settle {
        Settle::Provided => {
            if card.flag("dismissed") {
                return refused("credentialDismissed");
            }
            if card.flag("superseded") {
                return refused("credentialSuperseded");
            }
            match card.saved() {
                Ok(true) => {}
                Ok(false) => {
                    return user_error(
                        StatusCode::CONFLICT,
                        "notSavedYet",
                        Some(json!({ "label": card.label() })),
                    );
                }
                Err(response) => return *response,
            }
            if let Err(response) = card.resume() {
                return *response;
            }
            answer(StatusCode::OK, card.state())
        }
        Settle::Resume => {
            if card.flag("superseded") {
                return refused("credentialSuperseded");
            }
            let provided = card.is_true("provided");
            if provided == card.is_true("dismissed") {
                return refused("notReadyToResume");
            }
            if provided {
                match card.saved() {
                    Ok(true) => {}
                    Ok(false) => {
                        return user_error(
                            StatusCode::CONFLICT,
                            "noLongerConfigured",
                            Some(json!({ "label": card.label() })),
                        );
                    }
                    Err(response) => return *response,
                }
            }
            if let Err(response) = card.resume() {
                return *response;
            }
            answer(
                StatusCode::OK,
                json!({ "resumed": card.is_true("resumed") }),
            )
        }
        Settle::Dismiss => {
            if card.flag("superseded") {
                return refused("credentialSuperseded");
            }
            if !card.flag("provided")
                && let Err(response) = card.resume()
            {
                return *response;
            }
            answer(
                StatusCode::OK,
                json!({ "dismissed": true, "resumed": card.is_true("resumed") }),
            )
        }
    }
}

/// A message's `parentId` as stored: absent, `null`, a text id, or another JSON value.
#[derive(Clone, PartialEq)]
enum Link {
    Absent,
    Null,
    Text(String),
    Other,
}

/// The ids on the selected branch, as pinned Node's thread cache `load`, `isLinearPath` and `branchPath` give them:
/// a row stored without a `parentId` chains onto the row before it, an unbroken chain ending at the leaf is the whole
/// transcript, and any other is walked back from the leaf.
fn active_path(rows: Vec<(Option<String>, Link)>, stored_leaf: Option<&str>) -> HashSet<String> {
    let mut previous: Option<String> = None;
    let mut linear = true;
    let mut messages: Vec<(Option<String>, Link)> = Vec::with_capacity(rows.len());
    for (id, parent) in rows {
        let parent = match parent {
            Link::Absent => previous.clone().map_or(Link::Null, Link::Text),
            other => other,
        };
        let chained = match (&parent, &previous) {
            (Link::Null, None) => true,
            (Link::Text(parent), Some(previous)) => parent == previous,
            _ => false,
        };
        if id.is_none() || !chained {
            linear = false;
        }
        previous = id.clone();
        messages.push((id, parent));
    }
    let leaf = stored_leaf
        .filter(|leaf| !leaf.is_empty())
        .map(str::to_owned)
        .or(previous);
    let Some(leaf) = leaf.filter(|leaf| !leaf.is_empty()) else {
        return HashSet::new();
    };
    let last = messages.last().and_then(|(id, _)| id.as_deref());
    if linear && last == Some(leaf.as_str()) {
        return messages.into_iter().filter_map(|(id, _)| id).collect();
    }
    let follow = |link: &Link| match link {
        Link::Text(parent) if !parent.is_empty() => Some(parent.clone()),
        _ => None,
    };
    let mut path = HashSet::new();
    let mut wanted = Some(leaf);
    for (id, parent) in messages.iter().rev() {
        let Some(target) = &wanted else { break };
        if id.as_deref() != Some(target.as_str()) {
            continue;
        }
        path.insert(target.clone());
        wanted = follow(parent);
    }
    if let Some(mut parent) = wanted
        && !path.is_empty()
    {
        let by_id: HashMap<&str, &Link> = messages
            .iter()
            .filter_map(|(id, link)| id.as_deref().map(|id| (id, link)))
            .collect();
        while let Some(link) = by_id.get(parent.as_str()) {
            if !path.insert(parent.clone()) {
                break;
            }
            match follow(link) {
                Some(next) => parent = next,
                None => break,
            }
        }
    }
    path
}

fn name_words(name: &str) -> HashSet<String> {
    name_key(name)
        .split(' ')
        .filter(|word| word.encode_utf16().count() > 1 && !KIND_WORDS.contains(word))
        .map(str::to_owned)
        .collect()
}

/// `nameFit`: how many telling words two names share.
fn name_fit(asked: &str, name: &str) -> usize {
    let wanted = name_words(asked);
    name_words(name)
        .iter()
        .filter(|word| wanted.contains(*word))
        .count()
}

/// `fittingChoices`: the few items that share a telling word with what was asked, closest first.
fn fitting_choices(asked: &str, items: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut fits: Vec<(usize, (String, String))> = items
        .into_iter()
        .map(|item| (name_fit(asked, &item.1), item))
        .filter(|(fit, _)| *fit > 0)
        .collect();
    fits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| locale_compare(&a.1.1, &b.1.1)));
    fits.into_iter()
        .take(CHOICES_MAX)
        .map(|(_, item)| item)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use omb_backend::vault::store::{NewSecret, Source};
    use std::cell::RefCell;

    const VALUE: &str = "fake-card-value-0123456789";
    const BOT: &str = "b1";
    const THREAD: &str = "t1";

    #[derive(Default)]
    struct MemFiles {
        writes: RefCell<Vec<String>>,
    }

    impl VaultFiles for MemFiles {
        fn read(&self, _name: &str) -> io::Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn exists(&self, _name: &str) -> bool {
            false
        }

        fn write(&self, name: &str, _bytes: &[u8]) -> io::Result<()> {
            self.writes.borrow_mut().push(name.to_owned());
            Ok(())
        }
    }

    fn insert(db: &Connection, thread: &str, row: Value) {
        db.execute(
            "INSERT INTO messages (thread_id, id, at, role, kind, text, json) VALUES (?1, ?2, 1, 'bot', ?3, '', ?4)",
            (
                thread,
                row["id"].as_str().unwrap(),
                row["kind"].as_str().unwrap(),
                row.to_string(),
            ),
        )
        .unwrap();
    }

    fn card(id: &str, secret: Value) -> Value {
        json!({ "id": id, "role": "bot", "kind": "secret", "secret": secret })
    }

    fn custom(label: &str, extra: Value) -> Value {
        let mut secret = json!({ "target": CUSTOM_SECRET_TARGET, "label": label, "delivery": "ref", "requestKey": "rk1", "helpUrl": "" });
        for (key, value) in extra.as_object().unwrap() {
            secret[key] = value.clone();
        }
        secret
    }

    fn cards(files: &MemFiles) -> Cards {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE messages (thread_id TEXT NOT NULL, id TEXT NOT NULL, at INTEGER NOT NULL, role TEXT NOT NULL,
               kind TEXT NOT NULL, text TEXT, json TEXT NOT NULL, PRIMARY KEY (thread_id, id));
             CREATE TABLE thread_state (thread_id TEXT PRIMARY KEY, active_leaf_id TEXT);",
        )
        .unwrap();
        for row in [
            card("c-open", custom("Stripe secret key", json!({}))),
            card(
                "c-named",
                json!({ "target": "xaiApiKey", "label": "xAI API key", "requestKey": "rk2" }),
            ),
            card(
                "c-done",
                custom(
                    "Done key",
                    json!({ "provided": true, "resumed": true, "savedAt": 1 }),
                ),
            ),
            card(
                "c-waiting",
                custom("Waiting key", json!({ "provided": true, "savedAt": 1 })),
            ),
            card(
                "c-dismissed",
                custom("Gone key", json!({ "dismissed": true })),
            ),
            card(
                "c-provider",
                json!({ "target": "openaiApiKey", "label": "OpenAI API key", "requestKey": "rk3" }),
            ),
            json!({ "id": "c-text", "role": "bot", "kind": "text", "text": "hello" }),
            card("c-email", custom("Mailbox", json!({ "delivery": "email" }))),
            json!({ "id": "c-off", "parentId": "c-open", "role": "bot", "kind": "secret", "secret": custom("Off key", json!({})) }),
            json!({ "id": "tail", "parentId": "c-email", "role": "bot", "kind": "text", "text": "end" }),
        ] {
            insert(&db, THREAD, row);
        }
        insert(
            &db,
            "rt",
            json!({ "id": "r1", "role": "bot", "kind": "secret", "from": { "botId": "b2" }, "secret": custom("Room key", json!({})) }),
        );
        let mut vault = Vault::open(files);
        for (name, bots, ref_only) in [
            ("STRIPE_LIVE_KEY", Bots::All, false),
            ("Stripe secret key", Bots::All, false),
            ("Stripe ref", Bots::Some(vec!["b2".into()]), true),
            ("Other token", Bots::All, false),
        ] {
            vault
                .save_secret(
                    NewSecret {
                        name: name.into(),
                        value: Secret::new(VALUE),
                        source: Source::Settings,
                        bots,
                        ref_only,
                        person: None,
                    },
                    1,
                )
                .unwrap();
        }
        Cards {
            bots: vec![
                json!({ "id": BOT, "threadId": THREAD, "tasks": [] }),
                json!({ "id": "b2", "threadId": "t2", "tasks": [] }),
            ],
            rooms: vec![json!({ "id": "g1", "threadId": "rt", "memberIds": [BOT, "b2"] })],
            db: Some(db),
            vault,
        }
    }

    struct Call<'a> {
        method: Method,
        path: String,
        query: Option<&'a str>,
        content_type: Option<&'a str>,
        companion: bool,
        device: Option<&'a str>,
        body: String,
    }

    fn post(path: &str, body: Value) -> Call<'static> {
        Call {
            method: Method::POST,
            path: path.to_owned(),
            query: None,
            content_type: Some("application/json"),
            companion: false,
            device: None,
            body: body.to_string(),
        }
    }

    fn at(message: &str, action: &str) -> String {
        format!("/api/bots/{BOT}/secret-cards/{message}/{action}")
    }

    async fn call(cards: &Cards, call: Call<'_>) -> (StatusCode, Value, String) {
        let mut headers = HeaderMap::new();
        if let Some(kind) = call.content_type {
            headers.insert(header::CONTENT_TYPE, kind.parse().unwrap());
        }
        let incoming = Incoming {
            method: &call.method,
            path: &call.path,
            query: call.query,
            headers: &headers,
            companion: call.companion,
            device: call.device,
        };
        let response = match prepare(&incoming, Body::from(call.body)).await {
            Ok(prepared) => cards.settle(prepared),
            Err(response) => *response,
        };
        let status = response.status();
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        (status, serde_json::from_str::<Value>(&text).unwrap(), text)
    }

    fn envelope(thread: &str, target: &str, request_key: &str) -> Value {
        json!({
            "version": 1, "threadId": thread, "keyId": "A".repeat(22), "deviceId": "phone-1", "target": target,
            "requestKey": request_key, "encapsulatedKey": "E".repeat(87), "ciphertext": "C".repeat(40),
        })
    }

    fn phone_call(message: &str, body: Value) -> Call<'static> {
        Call {
            companion: true,
            device: Some("phone-1"),
            ..post(&at(message, "provide"), body)
        }
    }

    #[tokio::test]
    async fn save_refusals_follow_node_and_never_echo_the_value() {
        let files = MemFiles::default();
        let cards = cards(&files);
        let save = |message: &str, body: Value| post(&at(message, "save"), body);
        let (status, body, _) = call(
            &cards,
            Call {
                content_type: Some("text/plain"),
                ..save("c-open", json!({ "threadId": THREAD, "value": VALUE }))
            },
        )
        .await;
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(body["error"], JSON_ONLY);
        let (status, ..) = call(
            &cards,
            Call {
                body: format!(
                    "{{\"value\":\"{}\"}}",
                    "x".repeat(VAULT_VALUE_BODY_MAX_BYTES)
                ),
                ..save("c-open", json!({}))
            },
        )
        .await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        let (status, body, _) = call(&cards, save("c-open", json!(["not", "an", "object"]))).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["errorKey"], "serverError.secret.missing");
        assert_eq!(body["error"], "no such credential request");
        let wrong_bot = Call {
            path: "/api/bots/b2/secret-cards/c-open/save".to_owned(),
            ..save("c-open", json!({ "threadId": THREAD, "value": VALUE }))
        };
        let (status, _, text) = call(&cards, wrong_bot).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(!text.contains(VALUE));
        for message in ["c-text", "c-off", "nope"] {
            let (status, ..) = call(
                &cards,
                save(message, json!({ "threadId": THREAD, "value": VALUE })),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{message}");
        }
        let (status, body, _) = call(
            &cards,
            save("c-named", json!({ "threadId": THREAD, "value": VALUE })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["errorKey"], "serverError.secret.settingsCard");
        let (status, body, _) = call(
            &cards,
            save("c-dismissed", json!({ "threadId": THREAD, "value": VALUE })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["errorKey"], "serverError.secret.declined");
        let (status, body, _) = call(
            &cards,
            save("c-done", json!({ "threadId": THREAD, "value": VALUE })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["errorKey"], "serverError.secret.alreadySaved");
        for empty in [json!("   "), json!(5), Value::Null] {
            let (status, body, _) = call(
                &cards,
                save("c-open", json!({ "threadId": THREAD, "value": empty })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body["error"], "Enter the secret: up to 65536 bytes.");
            assert_eq!(body["errorParams"]["bytes"], 65536);
        }
        let (status, body, text) = call(
            &cards,
            save("c-open", json!({ "threadId": THREAD, "value": VALUE })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(body["error"], gaps::HAND_OVER);
        assert!(!text.contains(VALUE));
        let (status, body, text) = call(
            &cards,
            save("c-email", json!({ "threadId": THREAD, "value": VALUE })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["errorKey"], "serverError.secret.emailAndPassword");
        assert!(!text.contains(VALUE));
        let (status, body, _) = call(
            &cards,
            save(
                "c-email",
                json!({ "threadId": THREAD, "value": VALUE, "address": "me@example.com" }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(body["error"], gaps::EMAIL);
        assert!(files.writes.borrow().is_empty());
    }

    #[tokio::test]
    async fn a_room_card_answers_only_for_the_bot_that_asked() {
        let files = MemFiles::default();
        let cards = cards(&files);
        let (status, ..) = call(
            &cards,
            post(
                &at("r1", "save"),
                json!({ "threadId": "rt", "value": VALUE }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, body, _) = call(
            &cards,
            post(
                "/api/bots/b2/secret-cards/r1/save",
                json!({ "threadId": "rt", "value": VALUE }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(body["error"], gaps::HAND_OVER);
    }

    #[tokio::test]
    async fn settling_follows_node_and_needs_the_paused_turn() {
        let files = MemFiles::default();
        let cards = cards(&files);
        let settle =
            |message: &str, action: &str| post(&at(message, action), json!({ "threadId": THREAD }));
        let (status, body, _) = call(
            &cards,
            Call {
                body: "null".into(),
                ..settle("c-open", "dismiss")
            },
        )
        .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(body["error"].as_str().unwrap().contains("null"));
        let (status, body, _) = call(&cards, settle("c-open", "provided")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"], "Stripe secret key was not saved yet");
        assert_eq!(body["errorParams"]["label"], "Stripe secret key");
        let (status, body, _) = call(&cards, settle("c-dismissed", "provided")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["errorKey"], "serverError.secret.credentialDismissed");
        let (status, body, _) = call(&cards, settle("c-named", "provided")).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(body["error"], gaps::NAMED);
        let (status, body, _) = call(&cards, settle("c-done", "provided")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "provided": true, "resumed": true }));
        let (status, body, _) = call(&cards, settle("c-waiting", "provided")).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(body["error"], gaps::RESUME);
        let (status, body, _) = call(&cards, settle("c-open", "resume")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["errorKey"], "serverError.secret.notReadyToResume");
        let (status, body, _) = call(&cards, settle("c-done", "resume")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "resumed": true }));
        let (status, body, _) = call(&cards, settle("c-waiting", "resume")).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(body["error"], gaps::RESUME);
        let (status, body, _) = call(&cards, settle("c-done", "dismiss")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "dismissed": true, "resumed": true }));
        let (status, body, _) = call(&cards, settle("c-open", "dismiss")).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(body["error"], gaps::RESUME);
        let (status, ..) = call(
            &cards,
            post(&at("c-open", "dismiss"), json!({ "threadId": "t2" })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn saved_choices_name_fitting_secrets_without_values() {
        let files = MemFiles::default();
        let cards = cards(&files);
        let query = format!("threadId={THREAD}");
        let saved = Call {
            method: Method::GET,
            query: Some(&query),
            content_type: None,
            ..post(&at("c-open", "saved"), json!({}))
        };
        let (status, body, text) = call(&cards, saved).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let names: Vec<&str> = body["choices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|choice| choice["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["Stripe ref", "STRIPE_LIVE_KEY"]);
        assert!(!text.contains(VALUE));
        let id = body["choices"][0]["id"].as_str().unwrap().to_owned();
        let (status, body, _) = call(
            &cards,
            post(
                &at("c-open", "use"),
                json!({ "threadId": THREAD, "itemId": "nope" }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["errorKey"], "serverError.secret.unavailableLower");
        let (status, body, text) = call(
            &cards,
            post(
                &at("c-open", "use"),
                json!({ "threadId": THREAD, "itemId": id }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(body["error"], gaps::HAND_OVER);
        assert!(!text.contains(VALUE));
        let closed = Call {
            method: Method::GET,
            query: Some(&query),
            content_type: None,
            ..post(&at("c-done", "saved"), json!({}))
        };
        let (status, body, _) = call(&cards, closed).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "choices": [] }));
        let (status, ..) = call(
            &cards,
            Call {
                content_type: None,
                ..post(&at("c-open", "use"), json!({ "threadId": THREAD }))
            },
        )
        .await;
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }

    #[tokio::test]
    async fn phone_entry_follows_node_up_to_the_sealed_value() {
        let files = MemFiles::default();
        let cards = cards(&files);
        let good = envelope(THREAD, CUSTOM_SECRET_TARGET, "rk1");
        let (status, body, _) = call(&cards, post(&at("c-open", "provide"), good.clone())).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"], phone::NOT_PAIRED);
        let (status, body, _) = call(
            &cards,
            Call {
                device: Some("bad device"),
                ..phone_call("c-open", good.clone())
            },
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"], phone::UNVERIFIED);
        let (status, ..) = call(
            &cards,
            Call {
                content_type: Some("text/plain"),
                ..phone_call("c-open", good.clone())
            },
        )
        .await;
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
        let mut extra = good.clone();
        extra["value"] = json!(VALUE);
        let (status, body, text) = call(&cards, phone_call("c-open", extra)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], phone::INVALID);
        assert!(!text.contains(VALUE));
        let (status, ..) = call(
            &cards,
            phone_call("c-open", envelope(THREAD, "unknownKey", "rk1")),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, body, _) = call(&cards, phone_call("nope", good.clone())).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], phone::MISSING);
        let (status, body, _) = call(&cards, phone_call("c-dismissed", good.clone())).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"], phone::DISMISSED);
        let (status, body, _) = call(
            &cards,
            phone_call("c-provider", envelope(THREAD, "openaiApiKey", "rk3")),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"], phone::PROVIDER);
        let (status, body, _) = call(
            &cards,
            phone_call("c-open", envelope(THREAD, CUSTOM_SECRET_TARGET, "rk9")),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"], phone::NOT_THIS_REQUEST);
        let (status, body, _) = call(&cards, phone_call("c-open", good)).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(body["error"], gaps::PHONE);
    }

    #[tokio::test]
    async fn unknown_shapes_and_phone_only_routes_have_no_route() {
        let files = MemFiles::default();
        let cards = cards(&files);
        for (method, path) in [
            (Method::GET, at("c-open", "save")),
            (Method::POST, at("c-open", "saved")),
            (Method::POST, at("c-open", "other")),
            (
                Method::POST,
                "/api/bots/b.1/secret-cards/c-open/save".to_owned(),
            ),
        ] {
            let (status, body, _) = call(
                &cards,
                Call {
                    method: method.clone(),
                    ..post(&path, json!({}))
                },
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert_eq!(body["error"], format!("no route: {method} {path}"));
        }
        for action in ["provided", "use"] {
            let (status, ..) = call(
                &cards,
                Call {
                    companion: true,
                    device: Some("phone-1"),
                    ..post(&at("c-done", action), json!({ "threadId": THREAD }))
                },
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{action}");
        }
    }

    #[test]
    fn the_vault_is_opened_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = File::from(
            rustix::fs::open(dir.path(), folder::DIR, rustix::fs::Mode::empty()).unwrap(),
        );
        let files = ReadOnlyRoot(&root);
        assert!(files.write("logins.json.enc", b"x").is_err());
        assert!(files.read("logins.json.enc").unwrap().is_none());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn the_selected_branch_follows_node() {
        let text = |id: &str| Link::Text(id.to_owned());
        let row = |id: &str, parent: Link| (Some(id.to_owned()), parent);
        let ids = |set: HashSet<String>| {
            let mut ids: Vec<String> = set.into_iter().collect();
            ids.sort();
            ids
        };
        let chain = vec![
            row("a", Link::Absent),
            row("b", Link::Absent),
            row("c", text("b")),
        ];
        assert_eq!(ids(active_path(chain.clone(), None)), ["a", "b", "c"]);
        assert_eq!(ids(active_path(chain.clone(), Some(""))), ["a", "b", "c"]);
        assert_eq!(ids(active_path(chain, Some("b"))), ["a", "b"]);
        let forked = vec![
            row("a", Link::Null),
            row("b", text("a")),
            row("c", text("a")),
            row("d", text("b")),
        ];
        assert_eq!(ids(active_path(forked.clone(), None)), ["a", "b", "d"]);
        assert_eq!(ids(active_path(forked.clone(), Some("c"))), ["a", "c"]);
        assert!(active_path(forked, Some("gone")).is_empty());
        let later_parent = vec![
            row("b", text("a")),
            row("a", Link::Null),
            row("c", text("b")),
        ];
        assert_eq!(ids(active_path(later_parent, None)), ["a", "b", "c"]);
        let odd = vec![
            row("a", Link::Null),
            row("b", Link::Other),
            row("c", text("b")),
        ];
        assert_eq!(ids(active_path(odd, None)), ["b", "c"]);
        let cycle = vec![row("a", text("b")), row("b", text("a"))];
        assert_eq!(ids(active_path(cycle, Some("a"))), ["a", "b"]);
    }

    #[tokio::test]
    async fn a_label_in_an_answer_is_redacted_as_node_redacts_it() {
        let token = "ghp_FAKEfakeFAKEfakeFAKEfakeFAKEfake1234";
        let response = user_error(
            StatusCode::CONFLICT,
            "notSavedYet",
            Some(json!({ "label": format!("token={token}") })),
        );
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(!text.contains(token), "{text}");
        assert!(text.contains("was not saved yet"));
    }

    #[test]
    fn names_fit_by_telling_words() {
        assert_eq!(name_fit("Stripe secret key", "STRIPE_LIVE_KEY"), 1);
        assert_eq!(name_fit("API key", "Other token"), 0);
        let picked = fitting_choices(
            "Stripe live account",
            vec![
                ("1".into(), "stripe".into()),
                ("2".into(), "Stripe account".into()),
                ("3".into(), "github".into()),
            ],
        );
        assert_eq!(
            picked.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
            ["2", "1"]
        );
    }

    #[test]
    fn operation_ids_bind_the_card() {
        let parsed = Envelope::parse(&envelope(THREAD, CUSTOM_SECRET_TARGET, "rk1")).unwrap();
        let one = parsed.operation_id(BOT, "c-open").unwrap();
        assert_ne!(Some(one.clone()), parsed.operation_id(BOT, "c-other"));
        assert_eq!(one.len(), 43);
        assert!(parsed.operation_id(&"b".repeat(129), "c-open").is_none());
    }
}
