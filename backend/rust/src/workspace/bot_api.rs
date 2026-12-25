use super::{
    CompanionRead, FixtureRouter,
    admin_activity::{self, BotApiAction},
    audit::Audit,
    folder,
};
use crate::protocol::refusal_response;
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Path, Request, State},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use omb_backend::workspace_lease::WorkspaceLease;
use rustix::fs::{Mode, OFlags, fsync, openat};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json, value::RawValue};
use sha2::{Digest, Sha256};
use std::{fs::File, io, os::unix::fs::MetadataExt, sync::Arc};
use tokio::sync::{Mutex, Semaphore};

#[derive(Clone)]
struct Settings {
    app: FixtureRouter,
    audit: Arc<Audit>,
    lease: Arc<Mutex<WorkspaceLease>>,
    pending: Arc<Semaphore>,
}

pub(super) fn router(
    app: FixtureRouter,
    audit: Arc<Audit>,
    lease: Arc<Mutex<WorkspaceLease>>,
    pending: Arc<Semaphore>,
) -> Router {
    Router::new()
        .route("/api/bots/{id}/bot-api", get(root).post(root))
        .route("/api/bots/{id}/bot-api/{action}", post(action))
        .with_state(Settings {
            app,
            audit,
            lease,
            pending,
        })
}

const FILE: &str = "bot-api.json";
const FILE_LIMIT: usize = 2 * 1024 * 1024;
const MAX_SAFE_JS_INTEGER: u64 = (1 << 53) - 1;
const OFF: &str = "The Bot API is off for this bot";
const UNREADABLE: &str =
    "The saved Bot API settings could not be read. Repair bot-api.json before changing them.";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Credential {
    bot_id: String,
    pub(super) key_hash: String,
    created_at: f64,
    key_created_at: f64,
    call_count: u64,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    last_called_at: Option<f64>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl Credential {
    pub(super) fn marked_owner(&self) -> bool {
        self.extra.get("actsAsOwner") == Some(&Value::Bool(true))
    }

    pub(super) fn has_platform(&self) -> bool {
        self.extra
            .get("platform")
            .is_some_and(|platform| !platform.is_null())
    }

    /// An embedded platform installation owns this bot's API (`manager.platform(botId)?.tenant`).
    pub(super) fn tenant(&self) -> bool {
        self.extra
            .get("platform")
            .and_then(|platform| platform.get("tenant"))
            .is_some_and(|tenant| tenant.as_str().is_some_and(|tenant| !tenant.is_empty()))
    }

    fn valid(&self) -> bool {
        !self.bot_id.is_empty()
            && self.key_hash.len() == 64
            && self
                .key_hash
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
            && self.created_at >= 0.0
            && self.key_created_at >= 0.0
            && self.call_count <= MAX_SAFE_JS_INTEGER
            && self.last_called_at.is_none_or(|at| at >= 0.0)
            && self
                .extra
                .get("actsAsOwner")
                .is_none_or(|field| field == true)
            && self.extra.get("mintedBy").is_none_or(Value::is_string)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Attempt {
    pub(super) id: String,
    pub(super) bot_id: String,
    pub(super) received_at: f64,
    pub(super) outcome: Outcome,
    pub(super) status_code: u16,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    thread_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    preview: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    reason: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) repeats: Option<u64>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    as_owner: Option<bool>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Outcome {
    Accepted,
    Rejected,
}

impl Attempt {
    /// A call the door turned away: `BotApiManager.record` and `recordRefused` build exactly this row.
    pub(super) fn new(
        bot: &str,
        at: f64,
        status: u16,
        reason: Option<String>,
        preview: Option<String>,
    ) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            bot_id: bot.to_owned(),
            received_at: at,
            outcome: Outcome::Rejected,
            status_code: status,
            thread_id: None,
            preview,
            reason,
            repeats: None,
            as_owner: None,
        }
    }

    fn valid(&self) -> bool {
        !self.id.is_empty()
            && !self.bot_id.is_empty()
            && self.received_at >= 0.0
            && (100..=599).contains(&self.status_code)
            && self
                .repeats
                .is_none_or(|count| (1..=MAX_SAFE_JS_INTEGER).contains(&count))
            && self.as_owner != Some(false)
    }
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Deserialize, Serialize)]
pub(super) struct Credentials {
    version: u8,
    bots: Vec<Credential>,
    #[serde(default)]
    attempts: Vec<Box<RawValue>>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl Credentials {
    pub(super) fn empty() -> (Self, Vec<Attempt>) {
        (
            Self {
                version: 1,
                bots: Vec::new(),
                attempts: Vec::new(),
                extra: Map::new(),
            },
            Vec::new(),
        )
    }

    pub(super) fn record(&self, bot: &str) -> Option<&Credential> {
        self.bots.iter().find(|row| row.bot_id == bot)
    }

    /// `keep`: the row joins its bot's, and a bot's oldest row goes past `MAX_ATTEMPTS`; a row already kept is replaced.
    pub(super) fn put(&mut self, attempts: &mut Vec<Attempt>, row: Attempt) {
        let raw = serde_json::value::to_raw_value(&row).expect("attempt");
        if let Some(at) = attempts.iter().position(|kept| kept.id == row.id) {
            attempts[at] = row;
            self.attempts[at] = raw;
            return;
        }
        let bot = row.bot_id.clone();
        attempts.push(row);
        self.attempts.push(raw);
        let own: Vec<usize> = (0..attempts.len())
            .filter(|at| attempts[*at].bot_id == bot)
            .collect();
        if own.len() > omb_backend::bot_api_door::MAX_ATTEMPTS {
            attempts.remove(own[0]);
            self.attempts.remove(own[0]);
        }
    }

    pub(super) fn load(directory: &File) -> io::Result<(Self, Vec<Attempt>)> {
        let file: Self = match openat(
            directory,
            FILE,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => {
                let file = File::from(fd);
                if file.metadata()?.nlink() != 1 {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                let bytes = folder::read_file(file, FILE_LIMIT)?;
                serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))?
            }
            Err(Errno::NOENT) => Self {
                version: 1,
                bots: Vec::new(),
                attempts: Vec::new(),
                extra: Map::new(),
            },
            Err(error) => return Err(error.into()),
        };
        let attempts = file
            .attempts
            .iter()
            .map(|row| serde_json::from_str::<Attempt>(row.get()))
            .collect::<Result<Vec<_>, _>>()?;
        let mut seen = std::collections::HashSet::new();
        if file.version != 1
            || file
                .bots
                .iter()
                .any(|row| !row.valid() || !seen.insert(&row.bot_id))
            || attempts.iter().any(|row| !row.valid())
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok((file, attempts))
    }

    pub(super) fn save(&self, directory: &File) -> io::Result<()> {
        let bytes = serde_json::to_vec(self)?;
        if bytes.len() > FILE_LIMIT {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        folder::write_private_atomic(directory, FILE, ".rust-bot-api-", &bytes)?;
        if fsync(directory).is_err() {
            eprintln!("Could not sync the Bot API settings directory after saving");
        }
        Ok(())
    }

    fn mint(&mut self, bot: &str, index: Option<usize>) -> io::Result<String> {
        let mut random = [0_u8; 32];
        getrandom::fill(&mut random).map_err(io::Error::other)?;
        let key = format!("bak_{}", URL_SAFE_NO_PAD.encode(random));
        let hash = format!("{:x}", Sha256::digest(key.as_bytes()));
        let at = crate::workspace::now_ms()? as f64;
        if let Some(index) = index {
            let record = &mut self.bots[index];
            record.key_hash = hash;
            record.key_created_at = at;
            record.extra.remove("actsAsOwner");
            record.extra.remove("mintedBy");
        } else {
            self.bots.insert(
                0,
                Credential {
                    bot_id: bot.to_owned(),
                    key_hash: hash,
                    created_at: at,
                    key_created_at: at,
                    call_count: 0,
                    last_called_at: None,
                    extra: Map::new(),
                },
            );
        }
        Ok(key)
    }
}

enum Change {
    View,
    Enable,
    Rotate,
    Disable,
    RevokeOwner,
}

fn switch(bytes: &[u8]) -> Result<bool, String> {
    fn kind(value: Option<&Value>) -> &'static str {
        match value {
            None => "undefined",
            Some(Value::Null) => "null",
            Some(Value::Bool(_)) => "boolean",
            Some(Value::Number(_)) => "number",
            Some(Value::String(_)) => "string",
            Some(Value::Array(_)) => "array",
            Some(Value::Object(_)) => "object",
        }
    }
    let value = if bytes.is_empty() {
        Value::Object(Map::new())
    } else {
        omb_backend::json_input::from_str(&String::from_utf8_lossy(bytes))
            .map_err(|_| "invalid JSON body".to_owned())?
    };
    let body = value.as_object().ok_or_else(|| {
        format!(
            "Invalid input: expected object, received {}",
            kind(Some(&value))
        )
    })?;
    let enabled = body.get("enabled");
    enabled.and_then(Value::as_bool).ok_or_else(|| {
        format!(
            "enabled Invalid input: expected boolean, received {}",
            kind(enabled)
        )
    })
}

async fn root(
    State(writes): State<Settings>,
    Path(bot): Path<String>,
    request: Request,
) -> Response {
    handle(writes, bot, None, request).await
}

async fn action(
    State(writes): State<Settings>,
    Path((bot, action)): Path<(String, String)>,
    request: Request,
) -> Response {
    handle(writes, bot, Some(action), request).await
}

async fn handle(
    writes: Settings,
    bot: String,
    action: Option<String>,
    request: Request,
) -> Response {
    // A paired phone is let through by its own list, which leaves out a key that acts as the owner.
    let phone = request.extensions().get::<CompanionRead>().is_some();
    if phone && action.as_deref() == Some("acts-as-owner") {
        return error(StatusCode::NOT_FOUND, "no such Bot API action");
    }
    if !phone && let Err(refusal) = writes.app.desktop.authorize_write(request.headers()) {
        return refusal_response(refusal);
    }
    let change = match (request.method(), action.as_deref()) {
        (&Method::GET, None) => Change::View,
        (&Method::POST, Some("new-key")) => Change::Rotate,
        (&Method::POST, control @ (Some("acts-as-owner") | None)) => {
            let Ok(bytes) = to_bytes(request.into_body(), 1_000_000).await else {
                return error(StatusCode::PAYLOAD_TOO_LARGE, "body too large");
            };
            let enabled = match switch(&bytes) {
                Ok(enabled) => enabled,
                Err(message) => return error(StatusCode::BAD_REQUEST, &message),
            };
            match (control, enabled) {
                (None, true) => Change::Enable,
                (None, false) => Change::Disable,
                (Some(_), false) => Change::RevokeOwner,
                (Some(_), true) => {
                    return error(StatusCode::FORBIDDEN, "A key can't act as the owner here.");
                }
            }
        }
        _ => return error(StatusCode::NOT_FOUND, "no such Bot API action"),
    };
    let Ok(slot) = writes.pending.try_acquire_owned() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "workspace write in progress",
        );
    };
    let lease = writes.lease.lock_owned().await;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        if lease.ensure_current().is_err() {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "workspace lease is unavailable",
            );
        }
        let Ok(directory) = lease.open_root() else {
            return error(StatusCode::SERVICE_UNAVAILABLE, UNREADABLE);
        };
        let name = {
            let state = writes.app.workspace.state.lock().expect("workspace lock");
            let Some(target) = state.snapshot["bots"]
                .as_array()
                .expect("projected bots")
                .iter()
                .find(|candidate| candidate["id"] == bot)
            else {
                return error(StatusCode::NOT_FOUND, "no such bot");
            };
            (
                target["name"].as_str().map(str::to_owned),
                target["modelSelection"]["instanceId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            )
        };
        let (name, instance) = name;
        apply(
            &directory,
            &writes.audit,
            &bot,
            name.as_deref(),
            &instance,
            change,
        )
    })
    .await
    .unwrap_or_else(|_| save_failed())
}

fn apply(
    directory: &File,
    audit: &crate::workspace::audit::Audit,
    bot: &str,
    name: Option<&str>,
    instance: &str,
    change: Change,
) -> Response {
    let Ok((mut file, mut attempts)) = Credentials::load(directory) else {
        return error(StatusCode::SERVICE_UNAVAILABLE, UNREADABLE);
    };
    let index = file.bots.iter().position(|row| row.bot_id == bot);
    let mut key = None;
    let was_owner = index.is_some_and(|index| file.bots[index].extra.contains_key("actsAsOwner"));
    let action = match (change, index) {
        (Change::Rotate | Change::RevokeOwner, None) => return error(StatusCode::CONFLICT, OFF),
        (Change::Enable, None) | (Change::Rotate, Some(_)) => {
            let Ok(minted) = file.mint(bot, index) else {
                return save_failed();
            };
            key = Some(minted);
            Some(if index.is_some() {
                BotApiAction::KeyRotated
            } else {
                BotApiAction::Enabled
            })
        }
        (Change::Disable, Some(index)) => {
            file.bots.remove(index);
            Some(BotApiAction::Disabled)
        }
        (Change::RevokeOwner, Some(index)) if was_owner => {
            file.bots[index].extra.remove("actsAsOwner");
            Some(BotApiAction::OwnerRevoked)
        }
        _ => None,
    };
    if let Some(action) = action {
        super::bot_api_door::flush(&mut file, &mut attempts);
        if file.save(directory).is_err() {
            return save_failed();
        }
        if !matches!(action, BotApiAction::OwnerRevoked) {
            super::bot_api_door::forget_rate(bot);
        }
        let removed_owner =
            was_owner && matches!(action, BotApiAction::Disabled | BotApiAction::KeyRotated);
        let actions = [
            Some(action),
            removed_owner.then_some(BotApiAction::OwnerRevoked),
        ];
        if admin_activity::bot_api(audit, bot, name, actions.into_iter().flatten()).is_err() {
            eprintln!("Could not append Bot API settings activity");
        }
    }
    super::bot_api_door::overlay(&mut attempts);
    let record = file.bots.iter().find(|row| row.bot_id == bot);
    let acts_as_owner = record.is_some_and(|row| row.marked_owner())
        && super::bot_api_door::owner_available(directory);
    let mut body = json!({
        "enabled": record.is_some(),
        "actsAsOwner": acts_as_owner,
        "included": true, "tenantBound": record.is_some_and(|row| row.tenant() && !row.marked_owner()),
        "canTakeCalls": acts_as_owner || super::bot_api_door::confines(directory, instance), "canManage": true, "mayActAsOwner": false,
        "url": super::bot_api_door::endpoint(bot),
        "callCount": record.map_or(0, |row| row.call_count), "calls": [],
    });
    if let Some(record) = record {
        body["keyCreatedAt"] = json!(record.key_created_at);
        if let Some(at) = record.last_called_at {
            body["lastCalledAt"] = json!(at);
        }
        body["calls"] = json!(
            attempts
                .iter()
                .rev()
                .filter(|entry| entry.bot_id == bot && entry.received_at >= record.created_at)
                .take(10)
                .collect::<Vec<_>>()
        );
    }
    if let Some(key) = key {
        body["key"] = json!(key);
    }
    ([(header::CACHE_CONTROL, "private, no-store")], Json(body)).into_response()
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn save_failed() -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Could not save Bot API settings",
    )
}
