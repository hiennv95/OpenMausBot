//! Closed-app phone alerts (pinned Node `server/phone-push.ts`, `packages/phone-protocol/src/phone-push.ts`). A paired
//! phone registers its APNs or FCM device token; a notification that would reach a phone holding no live stream asks the
//! push relay of the control plane to wake it, with this installation's credential.
//!
//! Security invariant: a push is content-free (kind, a title from names alone or the routine's push line, opaque ids),
//! never a message body, a path or a secret. The credential travels only in the Authorization header of a request to
//! the control plane's own origin and is never logged. Nothing leaves this server until a phone registers.
mod relay;

pub use relay::{HttpRelay, Relay};

use serde_json::{Map, Number, Value, json};
use std::collections::HashMap;
use std::fs::{self, DirBuilder, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use tempfile::NamedTempFile;

pub const FILE: &str = "push-devices.json";
pub const ENABLED_ENV: &str = "OMB_PHONE_PUSH";
pub const CREDENTIAL_ENV: &str = "OMB_PUSH_CREDENTIAL";
pub const INSTALLATION_CREDENTIAL_ENV: &str = "OMB_INSTALLATION_CREDENTIAL";
pub const CONTROL_PLANE_ENV: &str = "OMB_CONTROL_PLANE_URL";
pub const DEFAULT_CONTROL_PLANE: &str = "https://accounts.openmausbot.com";
pub const TUNNEL_FILE: &str = "tunnel-account.json";
const TUNNEL_CREDENTIAL_FIELD: &str = "companionInstallationCredential";

pub const WIRE_VERSION: u8 = 1;
pub const REGISTER_PATH: &str = "/v1/installations/self/push/register";
pub const UNREGISTER_PATH: &str = "/v1/installations/self/push/unregister";
pub const SEND_PATH: &str = "/v1/installations/self/push/send";
pub const UNKNOWN_DEVICE: &str = "push_device_unknown";
pub const UNREGISTERED: &str = "push_device_unregistered";
pub const UNAVAILABLE: &str = "push_unavailable";

pub const KINDS: [&str; 4] = ["approval", "question", "sign-in", "done"];
pub const MAX_DEVICES: usize = 50;
pub const NAME_MAX: usize = 80;
pub const TITLE_MAX: usize = 200;
pub const BOT_CHANNELS_MAX: usize = 200;
pub const MUTED_BOTS_MAX: usize = 200;
pub const COALESCE_MS: u64 = 10_000;
pub const DEVICE_WINDOW_MS: u64 = 60 * 60_000;
pub const DEVICE_WINDOW_MAX: usize = 60;
pub const DEVICE_LOW_MAX: usize = 40;
pub const DEVICE_THROTTLE_MS: u64 = 60_000;
pub const MAX_AGE_MS: u64 = 10 * 60_000;
pub const RETRY_MS: [u64; 3] = [5_000, 30_000, 120_000];
pub const UNAVAILABLE_PAUSE_MS: u64 = 60 * 60_000;

fn all(text: &str, allowed: impl Fn(u8) -> bool) -> bool {
    text.bytes().all(allowed)
}

fn word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

pub fn apns_token(token: &str) -> bool {
    (64..=200).contains(&token.len())
        && all(token, |b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn fcm_token(token: &str) -> bool {
    (64..=4096).contains(&token.len()) && all(token, |b| word(b) || b == b':' || b == b'-')
}

pub fn pairing_tag(tag: &str) -> bool {
    (8..=64).contains(&tag.len()) && all(tag, |b| word(b) || b == b'-')
}

pub fn push_id(id: &str) -> bool {
    (1..=120).contains(&id.len()) && all(id, |b| word(b) || b == b'-')
}

fn collapse_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && all(id, |b| word(b) || matches!(b, b'.' | b':' | b'-'))
}

/// `PUSH_DEVICE_KEY`, as the phone routes mint it.
pub fn device_key(key: &str) -> bool {
    key.split_once(':').is_some_and(|(scheme, id)| {
        matches!(scheme, "companion" | "session")
            && (1..=128).contains(&id.len())
            && all(id, |b| word(b) || b == b'-')
    })
}

pub fn installation_credential(credential: &str) -> bool {
    credential
        .strip_prefix("omb_install_")
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(id, secret)| {
            let b64u = |b: u8| word(b) || b == b'-';
            id.len() == 22 && all(id, b64u) && secret.len() == 43 && all(secret, b64u)
        })
}

pub fn collapse_id_of(thread_id: &str, seq: u64) -> Option<String> {
    let id = format!("openmaus.{thread_id}.{seq}");
    (seq < (1 << 53) && collapse_id(&id)).then_some(id)
}

/// `phonePushEnabled`: OMB_PHONE_PUSH=0 or 1 wins over `features.phonePush` in config.json.
pub fn enabled(env: Option<&str>, config: &Value) -> bool {
    match env {
        Some("1") => true,
        Some("0") => false,
        _ => config["features"]["phonePush"] != false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access {
    pub control_plane: String,
    pub credential: String,
}

/// `normalizeControlPlaneURL`: an https origin, or http on loopback, with no path, query, fragment or user.
pub fn control_plane_origin(input: &str) -> Option<String> {
    let url = url::Url::parse(crate::js_data::trim(input)).ok()?;
    let host = url.host_str()?;
    let loopback = matches!(host, "localhost" | "127.0.0.1" | "[::1]");
    let allowed = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    (allowed
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none())
    .then(|| url.origin().ascii_serialization())
}

/// `PhonePushAccessSource.current` without the desktop app's private message and a Cloud home's Admin: the
/// installation credential from OMB_PUSH_CREDENTIAL, OMB_INSTALLATION_CREDENTIAL or `tunnel-account.json`, at
/// OMB_CONTROL_PLANE_URL when it is set.
pub fn access_from(env: &dyn Fn(&str) -> Option<String>, directory: &Path) -> Option<Access> {
    access(env, fs::read(directory.join(TUNNEL_FILE)).ok().as_deref())
}

/// `access_from` with the bytes of `tunnel-account.json`, when it could be read.
pub fn access(env: &dyn Fn(&str) -> Option<String>, tunnel: Option<&[u8]>) -> Option<Access> {
    let control_plane = match env(CONTROL_PLANE_ENV) {
        Some(url) => control_plane_origin(&url).unwrap_or_default(),
        None => DEFAULT_CONTROL_PLANE.to_owned(),
    };
    let from_env = [CREDENTIAL_ENV, INSTALLATION_CREDENTIAL_ENV]
        .into_iter()
        .filter_map(env)
        .map(|value| crate::js_data::trim(&value).to_owned())
        .find(|value| !value.is_empty());
    let credential = match from_env {
        Some(credential) => credential,
        None => {
            let document: Value = crate::json_input::from_slice(tunnel?).ok()?;
            document.get(TUNNEL_CREDENTIAL_FIELD)?.as_str()?.to_owned()
        }
    };
    (!control_plane.is_empty() && installation_credential(&credential)).then_some(Access {
        control_plane,
        credential,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Apns,
    Fcm,
}

impl Platform {
    fn name(self) -> &'static str {
        match self {
            Self::Apns => "apns",
            Self::Fcm => "fcm",
        }
    }

    fn token_valid(self, token: &str) -> bool {
        match self {
            Self::Apns => apns_token(token),
            Self::Fcm => fcm_token(token),
        }
    }
}

/// A phone's `PUT /api/push/device` body, as `registrationSchema` takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    pub platform: Platform,
    pub token: String,
    pub sandbox: bool,
    pub pairing: Option<String>,
    pub kinds: Option<Vec<String>>,
    pub bot_channels: Option<Vec<String>>,
    pub muted_bots: Option<Vec<String>>,
    pub routine_reports: Option<bool>,
}

fn id_list(value: &Value, max: usize, valid: impl Fn(&str) -> bool) -> Option<Vec<String>> {
    let items = value.as_array()?;
    if items.len() > max {
        return None;
    }
    items
        .iter()
        .map(|item| item.as_str().filter(|text| valid(text)).map(str::to_owned))
        .collect()
}

fn kinds_of(value: &Value) -> Option<Vec<String>> {
    id_list(value, KINDS.len(), |kind| KINDS.contains(&kind))
}

impl Registration {
    pub fn parse(body: &Value) -> Option<Self> {
        let object = body.as_object()?;
        let platform = match object.get("platform")?.as_str()? {
            "apns" => Platform::Apns,
            "fcm" => Platform::Fcm,
            _ => return None,
        };
        let allowed: &[&str] = match platform {
            Platform::Apns => &[
                "platform",
                "token",
                "environment",
                "pairing",
                "kinds",
                "mutedBots",
                "routineReports",
            ],
            Platform::Fcm => &[
                "platform",
                "token",
                "environment",
                "pairing",
                "kinds",
                "botChannels",
                "mutedBots",
                "routineReports",
            ],
        };
        if object.keys().any(|key| !allowed.contains(&key.as_str())) {
            return None;
        }
        let trimmed = crate::js_data::trim(object.get("token")?.as_str()?);
        let token = match platform {
            Platform::Apns => trimmed.to_lowercase(),
            Platform::Fcm => trimmed.to_owned(),
        };
        if !platform.token_valid(&token) {
            return None;
        }
        let sandbox = match (platform, object.get("environment")) {
            (_, None) => false,
            (Platform::Apns, Some(Value::String(environment))) => match environment.as_str() {
                "production" => false,
                "sandbox" => true,
                _ => return None,
            },
            (Platform::Fcm, Some(Value::String(environment))) if environment == "production" => {
                false
            }
            _ => return None,
        };
        let optional =
            |name: &str, parse: &dyn Fn(&Value) -> Option<Vec<String>>| match object.get(name) {
                None => Some(None),
                Some(value) => parse(value).map(Some),
            };
        let pairing = match object.get("pairing") {
            None => None,
            Some(Value::String(tag)) if pairing_tag(tag) => Some(tag.clone()),
            Some(_) => return None,
        };
        let routine_reports = match object.get("routineReports") {
            None => None,
            Some(Value::Bool(on)) => Some(*on),
            Some(_) => return None,
        };
        Some(Self {
            platform,
            token,
            sandbox,
            pairing,
            kinds: optional("kinds", &kinds_of)?,
            bot_channels: optional("botChannels", &|value| {
                id_list(value, BOT_CHANNELS_MAX, push_id)
            })?,
            muted_bots: optional("mutedBots", &|value| {
                id_list(value, MUTED_BOTS_MAX, push_id)
            })?,
            routine_reports,
        })
    }
}

/// One saved registration, in `push-devices.json` as pinned Node writes it.
#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    pub key: String,
    pub platform: Platform,
    pub token: String,
    pub sandbox: bool,
    pub pairing: Option<String>,
    pub kinds: Vec<String>,
    pub bot_channels: Option<Vec<String>>,
    pub muted_bots: Option<Vec<String>>,
    pub routine_reports_off: bool,
    pub created_at: Number,
    pub updated_at: Number,
}

fn dedupe(items: &[String]) -> Vec<String> {
    let mut seen = Vec::new();
    for item in items {
        if !seen.contains(item) {
            seen.push(item.clone());
        }
    }
    seen
}

impl Device {
    fn parse(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let key = object
            .get("key")?
            .as_str()
            .filter(|key| device_key(key))?
            .to_owned();
        let platform = match object.get("platform")?.as_str()? {
            "apns" => Platform::Apns,
            "fcm" => Platform::Fcm,
            _ => return None,
        };
        let token = object.get("token")?.as_str()?.to_owned();
        let sandbox = match object.get("environment")?.as_str()? {
            "production" => false,
            "sandbox" => true,
            _ => return None,
        };
        let pairing = match object.get("pairing") {
            None => None,
            Some(Value::String(tag)) if pairing_tag(tag) => Some(tag.clone()),
            Some(_) => return None,
        };
        let list = |name: &str, max: usize| match object.get(name) {
            None => Some(None),
            Some(value) => id_list(value, max, push_id).map(Some),
        };
        let routine_reports_off = match object.get("routineReports") {
            None => false,
            Some(Value::Bool(false)) => true,
            Some(_) => return None,
        };
        let number = |name: &str| object.get(name)?.as_number().cloned();
        let device = Self {
            kinds: kinds_of(object.get("kinds")?)?,
            bot_channels: list("botChannels", BOT_CHANNELS_MAX)?,
            muted_bots: list("mutedBots", MUTED_BOTS_MAX)?,
            created_at: number("createdAt")?,
            updated_at: number("updatedAt")?,
            key,
            platform,
            token,
            sandbox,
            pairing,
            routine_reports_off,
        };
        platform.token_valid(&device.token).then_some(device)
    }

    fn to_json(&self) -> Value {
        let mut object = Map::new();
        object.insert("key".into(), json!(self.key));
        object.insert("platform".into(), json!(self.platform.name()));
        object.insert("token".into(), json!(self.token));
        object.insert("environment".into(), json!(self.environment()));
        if let Some(pairing) = &self.pairing {
            object.insert("pairing".into(), json!(pairing));
        }
        object.insert("kinds".into(), json!(self.kinds));
        if let Some(channels) = &self.bot_channels {
            object.insert("botChannels".into(), json!(channels));
        }
        if let Some(muted) = &self.muted_bots {
            object.insert("mutedBots".into(), json!(muted));
        }
        if self.routine_reports_off {
            object.insert("routineReports".into(), json!(false));
        }
        object.insert("createdAt".into(), Value::Number(self.created_at.clone()));
        object.insert("updatedAt".into(), Value::Number(self.updated_at.clone()));
        Value::Object(object)
    }

    fn environment(&self) -> &'static str {
        if self.sandbox {
            "sandbox"
        } else {
            "production"
        }
    }

    /// `publicDevice`: what the phone reads back, never its token.
    pub fn public(&self) -> Value {
        let mut object = Map::new();
        object.insert("platform".into(), json!(self.platform.name()));
        object.insert("environment".into(), json!(self.environment()));
        if let Some(pairing) = &self.pairing {
            object.insert("pairing".into(), json!(pairing));
        }
        object.insert("kinds".into(), json!(self.kinds));
        if self.platform == Platform::Fcm {
            object.insert(
                "botChannels".into(),
                json!(self.bot_channels.clone().unwrap_or_default()),
            );
        }
        object.insert(
            "mutedBots".into(),
            json!(self.muted_bots.clone().unwrap_or_default()),
        );
        object.insert("routineReports".into(), json!(!self.routine_reports_off));
        object.insert("updatedAt".into(), Value::Number(self.updated_at.clone()));
        Value::Object(object)
    }

    fn silenced(&self, bot_id: &str, routine: bool) -> bool {
        self.muted_bots
            .as_ref()
            .is_some_and(|muted| muted.iter().any(|id| id == bot_id))
            || (routine && self.routine_reports_off)
    }

    fn register_body(&self) -> Value {
        match self.platform {
            Platform::Apns => {
                json!({ "v": WIRE_VERSION, "platform": "apns", "token": self.token, "environment": self.environment() })
            }
            Platform::Fcm => json!({ "v": WIRE_VERSION, "platform": "fcm", "token": self.token }),
        }
    }

    fn unregister_body(&self) -> Value {
        json!({ "v": WIRE_VERSION, "platform": self.platform.name(), "token": self.token })
    }
}

/// The saved registrations; a file that is missing, or one pinned Node would refuse, reads as none.
pub fn read_devices(directory: &Path) -> (Vec<Device>, bool) {
    let Ok(bytes) = fs::read(directory.join(FILE)) else {
        return (Vec::new(), true);
    };
    let Ok(file) = crate::json_input::from_slice::<Value>(&bytes) else {
        return (Vec::new(), true);
    };
    let devices = (file["version"] == 1)
        .then(|| file["devices"].as_array())
        .flatten()
        .filter(|devices| devices.len() <= MAX_DEVICES)
        .and_then(|devices| {
            devices
                .iter()
                .map(Device::parse)
                .collect::<Option<Vec<_>>>()
        });
    match devices {
        Some(devices) => (devices, true),
        None => (Vec::new(), false),
    }
}

pub fn write_devices(directory: &Path, devices: &[Device]) -> io::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)?;
    let file =
        json!({ "version": 1, "devices": devices.iter().map(Device::to_json).collect::<Vec<_>>() });
    let mut text = serde_json::to_string_pretty(&file).map_err(io::Error::other)?;
    text.push('\n');
    let mut staged = NamedTempFile::new_in(directory)?;
    staged
        .as_file()
        .set_permissions(Permissions::from_mode(0o600))?;
    staged.write_all(text.as_bytes())?;
    staged.as_file().sync_all()?;
    staged
        .persist(directory.join(FILE))
        .map_err(|taken| taken.error)?;
    Ok(())
}

/// The fields a push reads from a `notify` frame's notification: never its `body`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pushable {
    pub kind: String,
    pub bot_id: String,
    pub bot_name: String,
    pub thread_id: String,
    pub routine: bool,
    pub push_line: Option<Value>,
}

impl Pushable {
    pub fn of(value: &Value) -> Option<Self> {
        let text = |name: &str| value.get(name)?.as_str().map(str::to_owned);
        Some(Self {
            kind: text("kind")?,
            bot_id: text("botId")?,
            bot_name: text("botName")?,
            thread_id: text("threadId")?,
            routine: value.get("routine") == Some(&Value::Bool(true)),
            push_line: value
                .get("pushLine")
                .filter(|line| line.is_string())
                .cloned(),
        })
    }
}

/// `clip`: control characters become spaces, then at most `max` code points with an ellipsis.
pub fn clip(value: &str, max: usize) -> String {
    let spaced: String = value
        .chars()
        .map(|c| {
            if c.is_control() || c == '\u{2028}' || c == '\u{2029}' {
                ' '
            } else {
                c
            }
        })
        .collect();
    let points: Vec<char> = crate::js_data::trim(&spaced).chars().collect();
    if points.len() > max {
        let mut clipped: String = points[..max - 1].iter().collect();
        clipped.push('…');
        clipped
    } else {
        points.into_iter().collect()
    }
}

/// The English of `src/locales/en.json` for each kind's title.
fn title_line(kind: &str, who: &str) -> String {
    match kind {
        "approval" => format!("{who} needs approval"),
        "question" => format!("{who} has a question"),
        "sign-in" => format!("{who} needs you to sign in to a website"),
        _ => format!("{who} finished"),
    }
}

/// `phonePushNotification`: the push for one notification, or none when a closed app is not woken for its kind or an
/// id is not one the relay takes.
pub fn notification(pushable: &Pushable, room: Option<(&str, &str)>) -> Option<Value> {
    if !KINDS.contains(&pushable.kind.as_str())
        || !push_id(&pushable.bot_id)
        || !push_id(&pushable.thread_id)
    {
        return None;
    }
    let bot_name = match clip(&pushable.bot_name, NAME_MAX) {
        name if name.is_empty() => "MausBot".to_owned(),
        name => name,
    };
    let room = room
        .filter(|(id, _)| push_id(id))
        .map(|(id, name)| (id, clip(name, NAME_MAX)));
    let line = (pushable.kind == "done")
        .then(|| crate::routines::input::push_line(pushable.push_line.as_ref()))
        .flatten();
    let title = match line {
        Some(line) => format!("{bot_name}: {line}"),
        None => title_line(&pushable.kind, &bot_name),
    };
    let mut push = json!({
        "kind": pushable.kind,
        "title": clip(&title, TITLE_MAX),
        "botId": pushable.bot_id,
        "botName": bot_name,
        "threadId": pushable.thread_id,
    });
    if let Some((id, name)) = room.filter(|(_, name)| !name.is_empty()) {
        push["roomId"] = json!(id);
        push["roomName"] = json!(name);
    }
    Some(push)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayAnswer {
    pub status: u16,
    pub code: Option<String>,
    pub retry_after_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    Dropped,
    Stale,
    Live,
    Gone,
    Failed,
    Retry,
    Paused,
    Throttled,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub key: String,
    pub slot: String,
    pub push: Value,
    pub bot_id: String,
    pub kind: String,
    pub routine: bool,
    pub collapse_id: Option<String>,
    pub queued_at: u64,
    pub not_before: u64,
    pub attempts: usize,
}

/// A relay call the caller makes after the state changed: Node fires these without waiting.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub path: &'static str,
    pub body: Value,
}

#[derive(Debug)]
pub struct TooManyPhones;

impl std::fmt::Display for TooManyPhones {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "At most {MAX_DEVICES} phones can get alerts from this computer."
        )
    }
}

/// What a push attempt sends, decided before the relay is called.
#[derive(Debug, Clone, PartialEq)]
pub struct Attempt {
    pub send: Value,
    pub register: Value,
}

/// The saved registrations, the hourly counts and the outbox. Every method takes the time it acts at, so the state is
/// the same whatever clock drives it.
#[derive(Debug)]
pub struct State {
    directory: PathBuf,
    devices: Vec<Device>,
    sent: HashMap<String, Vec<u64>>,
    last_by_slot: HashMap<String, u64>,
    outbox: Vec<Job>,
    paused_until: u64,
    phone_paused_until: HashMap<String, u64>,
}

impl State {
    /// The saved registrations, and whether they could be read.
    pub fn open(directory: &Path) -> (Self, bool) {
        let (devices, readable) = read_devices(directory);
        (
            Self {
                directory: directory.to_owned(),
                devices,
                sent: HashMap::new(),
                last_by_slot: HashMap::new(),
                outbox: Vec::new(),
                paused_until: 0,
                phone_paused_until: HashMap::new(),
            },
            readable,
        )
    }

    pub fn devices(&self) -> &[Device] {
        &self.devices
    }

    pub fn device(&self, key: &str) -> Option<&Device> {
        self.devices.iter().find(|device| device.key == key)
    }

    pub fn pending(&self) -> &[Job] {
        &self.outbox
    }

    fn persist(&self) -> io::Result<()> {
        write_devices(&self.directory, &self.devices)
    }

    fn recent(&mut self, key: &str, now: u64) -> usize {
        let recent: Vec<u64> = self
            .sent
            .get(key)
            .map(|times| {
                times
                    .iter()
                    .copied()
                    .filter(|at| now.saturating_sub(*at) < DEVICE_WINDOW_MS)
                    .collect()
            })
            .unwrap_or_default();
        let count = recent.len();
        if count == 0 {
            self.sent.remove(key);
        } else {
            self.sent.insert(key.to_owned(), recent);
        }
        count
    }

    /// Whether one more push fits this phone's hour at this priority, and the relay has not asked to leave it alone.
    pub fn room_for(&mut self, key: &str, ask: bool, now: u64) -> bool {
        if self.phone_paused_until.get(key).copied().unwrap_or(0) > now {
            return false;
        }
        self.recent(key, now)
            < if ask {
                DEVICE_WINDOW_MAX
            } else {
                DEVICE_LOW_MAX
            }
    }

    fn note_sent(&mut self, key: &str, now: u64) {
        self.recent(key, now);
        self.sent.entry(key.to_owned()).or_default().push(now);
    }

    /// The relay said this phone is over a limit: leave it alone for the wait it named, and drop what waits for it.
    pub fn throttle(&mut self, key: &str, retry_after_ms: Option<u64>, now: u64) {
        let wait = retry_after_ms
            .unwrap_or(DEVICE_THROTTLE_MS)
            .clamp(1_000, 60 * 60_000);
        self.phone_paused_until.insert(key.to_owned(), now + wait);
        self.outbox.retain(|job| job.key != key);
    }

    fn drop_from_relay(&self, device: &Device) -> Option<Call> {
        (!self.devices.iter().any(|other| other.token == device.token)).then(|| Call {
            path: UNREGISTER_PATH,
            body: device.unregister_body(),
        })
    }

    /// `register`'s change here: the saved registration, and an unregister of a replaced token. The caller then asks
    /// the relay to register the device when push is on.
    pub fn register(
        &mut self,
        key: &str,
        input: &Registration,
        now: Number,
    ) -> io::Result<Result<(Device, Option<Call>), TooManyPhones>> {
        let previous = self.device(key).cloned();
        let others: Vec<Device> = self
            .devices
            .iter()
            .filter(|device| device.key != key && device.token != input.token)
            .cloned()
            .collect();
        if previous.is_none() && others.len() >= MAX_DEVICES {
            return Ok(Err(TooManyPhones));
        }
        let kinds = match &input.kinds {
            Some(kinds) => dedupe(kinds),
            None => KINDS.iter().map(|kind| (*kind).to_owned()).collect(),
        };
        let next = Device {
            key: key.to_owned(),
            platform: input.platform,
            token: input.token.clone(),
            sandbox: input.platform == Platform::Apns && input.sandbox,
            pairing: input.pairing.clone(),
            kinds,
            bot_channels: input
                .bot_channels
                .as_ref()
                .filter(|channels| input.platform == Platform::Fcm && !channels.is_empty())
                .map(|channels| dedupe(channels)),
            muted_bots: input
                .muted_bots
                .as_ref()
                .filter(|muted| !muted.is_empty())
                .map(|muted| dedupe(muted)),
            routine_reports_off: input.routine_reports == Some(false),
            created_at: previous
                .as_ref()
                .map_or_else(|| now.clone(), |device| device.created_at.clone()),
            updated_at: now,
        };
        self.devices = others;
        self.devices.push(next.clone());
        self.persist()?;
        self.outbox
            .retain(|job| job.key != key || !next.silenced(&job.bot_id, job.routine));
        let drop = previous
            .filter(|previous| previous.token != next.token)
            .and_then(|previous| self.drop_from_relay(&previous));
        Ok(Ok((next, drop)))
    }

    /// The phone asked to stop, or was unpaired or revoked: the unregister call, when it was registered.
    pub fn remove(&mut self, key: &str) -> io::Result<Option<Option<Call>>> {
        let Some(device) = self.device(key).cloned() else {
            return Ok(None);
        };
        self.devices.retain(|candidate| candidate.key != key);
        self.persist()?;
        self.outbox.retain(|job| job.key != key);
        Ok(Some(self.drop_from_relay(&device)))
    }

    /// `offer`: a `notify` frame left as `seq`. Each phone that holds no live stream, wants this kind and would have
    /// been shown the frame gets a push queued. True when the outbox should be drained.
    pub fn offer(
        &mut self,
        notification_value: &Value,
        seq: u64,
        room: Option<(&str, &str)>,
        live: &dyn Fn(&str) -> bool,
        reaches: &dyn Fn(&str) -> bool,
        now: u64,
    ) -> bool {
        if self.devices.is_empty() {
            return false;
        }
        let Some(pushable) = Pushable::of(notification_value) else {
            return false;
        };
        let Some(push) = notification(&pushable, room) else {
            return false;
        };
        let collapse = collapse_id_of(&pushable.thread_id, seq);
        let routine = pushable.kind == "done" && pushable.routine;
        let devices = self.devices.clone();
        for device in devices {
            if !device.kinds.contains(&pushable.kind)
                || device.silenced(&pushable.bot_id, routine)
                || self
                    .phone_paused_until
                    .get(&device.key)
                    .copied()
                    .unwrap_or(0)
                    > now
                || live(&device.key)
                || !reaches(&device.key)
            {
                continue;
            }
            let slot = format!("{}|{}|{}", device.key, pushable.kind, pushable.thread_id);
            let waiting = self.outbox.iter().position(|job| job.slot == slot);
            if waiting.is_none()
                && self
                    .last_by_slot
                    .get(&slot)
                    .is_some_and(|last| now.saturating_sub(*last) < COALESCE_MS)
            {
                continue;
            }
            let job = Job {
                key: device.key.clone(),
                slot,
                push: push.clone(),
                bot_id: pushable.bot_id.clone(),
                kind: pushable.kind.clone(),
                routine,
                collapse_id: collapse.clone(),
                queued_at: now,
                not_before: waiting.map_or(now, |at| self.outbox[at].not_before),
                attempts: waiting.map_or(0, |at| self.outbox[at].attempts),
            };
            match waiting {
                Some(at) => self.outbox[at] = job,
                None => self.outbox.push(job),
            }
        }
        true
    }

    /// The next push that is due, taken out of the outbox; none while the relay is paused.
    pub fn next_due(&mut self, now: u64) -> Option<Job> {
        if now < self.paused_until {
            return None;
        }
        let at = self.outbox.iter().position(|job| job.not_before <= now)?;
        Some(self.outbox.remove(at))
    }

    /// When the outbox is next due, if it holds anything.
    pub fn next_wake(&self) -> Option<u64> {
        let earliest = self.outbox.iter().map(|job| job.not_before).min()?;
        Some(earliest.max(self.paused_until))
    }

    /// What a due push sends, or why it is not sent.
    pub fn prepare(
        &mut self,
        job: &Job,
        enabled: bool,
        via_installation: bool,
        live: bool,
        now: u64,
    ) -> Result<Attempt, Outcome> {
        let Some(device) = self.device(&job.key).cloned() else {
            return Err(Outcome::Gone);
        };
        if !enabled {
            return Err(Outcome::Gone);
        }
        if device.silenced(&job.bot_id, job.routine) {
            return Err(Outcome::Dropped);
        }
        if now.saturating_sub(job.queued_at) > MAX_AGE_MS {
            return Err(Outcome::Stale);
        }
        if live {
            return Err(Outcome::Live);
        }
        if !self.room_for(&job.key, job.kind != "done", now) {
            return Err(Outcome::Dropped);
        }
        let mut send = Map::new();
        send.insert("v".into(), json!(WIRE_VERSION));
        send.insert("token".into(), json!(device.token));
        if let Some(pairing) = &device.pairing {
            send.insert("pairing".into(), json!(pairing));
        }
        if let Some(collapse) = &job.collapse_id {
            send.insert("collapseId".into(), json!(collapse));
        }
        if via_installation
            && device
                .bot_channels
                .as_ref()
                .is_some_and(|channels| channels.contains(&job.bot_id))
        {
            send.insert("botChannel".into(), json!(true));
        }
        send.insert("notification".into(), job.push.clone());
        Ok(Attempt {
            send: Value::Object(send),
            register: device.register_body(),
        })
    }

    /// After a re-registration: whether the push still goes, as the phone may have gone or muted it meanwhile.
    pub fn still_wanted(&self, job: &Job) -> Result<(), Outcome> {
        match self.device(&job.key) {
            None => Err(Outcome::Gone),
            Some(device) if device.silenced(&job.bot_id, job.routine) => Err(Outcome::Dropped),
            Some(_) => Ok(()),
        }
    }

    /// The relay's answer to a push, settled; a retry or a pause updates the outbox as `drain` does.
    pub fn settle(
        &mut self,
        job: Job,
        answer: Option<&RelayAnswer>,
        now: u64,
    ) -> io::Result<Outcome> {
        let outcome = self.outcome(&job, answer, now)?;
        self.requeue(job, outcome, now);
        Ok(outcome)
    }

    /// An outcome decided before the relay was called, applied to the outbox.
    pub fn requeue(&mut self, job: Job, outcome: Outcome, now: u64) {
        match outcome {
            Outcome::Retry => {
                if let Some(wait) = RETRY_MS.get(job.attempts)
                    && !self.outbox.iter().any(|waiting| waiting.slot == job.slot)
                {
                    self.outbox.push(Job {
                        attempts: job.attempts + 1,
                        not_before: now + wait,
                        ..job
                    });
                }
            }
            Outcome::Paused => self.outbox.clear(),
            _ => {}
        }
    }

    fn outcome(
        &mut self,
        job: &Job,
        answer: Option<&RelayAnswer>,
        now: u64,
    ) -> io::Result<Outcome> {
        let Some(answer) = answer else {
            return Ok(Outcome::Retry);
        };
        if answer.status < 300 {
            self.note_sent(&job.key, now);
            self.last_by_slot.insert(job.slot.clone(), now);
            if self.last_by_slot.len() > 2_000 {
                self.last_by_slot.clear();
            }
            return Ok(Outcome::Sent);
        }
        if answer.status == 410 || answer.code.as_deref() == Some(UNREGISTERED) {
            if let Some(token) = self.device(&job.key).map(|device| device.token.clone()) {
                self.devices.retain(|candidate| candidate.token != token);
                self.persist()?;
            }
            return Ok(Outcome::Gone);
        }
        if answer.code.as_deref() == Some(UNAVAILABLE)
            || answer.status == 401
            || answer.status == 404
        {
            self.paused_until = self
                .paused_until
                .max(now + UNAVAILABLE_PAUSE_MS.clamp(1_000, 6 * 60 * 60_000));
            return Ok(Outcome::Paused);
        }
        if answer.status == 429 {
            self.throttle(&job.key, answer.retry_after_ms, now);
            return Ok(Outcome::Throttled);
        }
        if answer.status >= 500 {
            return Ok(Outcome::Retry);
        }
        Ok(Outcome::Failed)
    }
}

fn gone_channel() -> &'static tokio::sync::broadcast::Sender<String> {
    static GONE: OnceLock<tokio::sync::broadcast::Sender<String>> = OnceLock::new();
    GONE.get_or_init(|| tokio::sync::broadcast::channel(256).0)
}

/// A paired phone was revoked or its session ended (`session:<id>` or `companion:<id>`): its alerts stop.
pub fn phone_gone(key: String) {
    let _ = gone_channel().send(key);
}

/// Every key `phone_gone` names from now on.
pub fn gone_keys() -> tokio::sync::broadcast::Receiver<String> {
    gone_channel().subscribe()
}

/// The phone push service: the state behind a lock that is never held across a relay call, and the relay.
pub struct PhonePush<R> {
    state: Mutex<State>,
    relay: R,
    wake: tokio::sync::Notify,
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

impl<R: Relay> PhonePush<R> {
    pub fn new(state: State, relay: R) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(state),
            relay,
            wake: tokio::sync::Notify::new(),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn status(&self, enabled: bool) -> &'static str {
        if !enabled {
            "off"
        } else if self.relay.access().is_none() {
            "no-account"
        } else {
            "on"
        }
    }

    pub fn answer(&self, key: &str, enabled: bool) -> Value {
        let device = self.state().device(key).map(Device::public);
        json!({ "push": self.status(enabled), "device": device })
    }

    async fn fire(&self, call: Option<Call>) {
        if let Some(call) = call {
            self.relay.post(call.path, &call.body).await;
        }
    }

    /// `register`: switched off, nothing is kept. The `relay` field is `registered`, `pending` or `off`.
    pub async fn register(
        &self,
        key: &str,
        input: &Registration,
        enabled: bool,
    ) -> io::Result<Result<Value, TooManyPhones>> {
        if !enabled {
            let mut answer = self.answer(key, enabled);
            answer["relay"] = json!("off");
            return Ok(Ok(answer));
        }
        let saved = self.state().register(key, input, Number::from(now_ms()))?;
        let (device, drop) = match saved {
            Ok(saved) => saved,
            Err(full) => return Ok(Err(full)),
        };
        self.fire(drop).await;
        let relay = if self.status(enabled) != "on" {
            "off"
        } else {
            match self
                .relay
                .post(REGISTER_PATH, &device.register_body())
                .await
            {
                Some(answer) if answer.status < 300 => "registered",
                _ => "pending",
            }
        };
        let mut answer = self.answer(key, enabled);
        answer["relay"] = json!(relay);
        Ok(Ok(answer))
    }

    pub async fn remove(&self, key: &str) -> io::Result<bool> {
        let removed = self.state().remove(key)?;
        match removed {
            None => Ok(false),
            Some(call) => {
                self.fire(call).await;
                Ok(true)
            }
        }
    }

    pub fn offer(
        &self,
        notification: &Value,
        seq: u64,
        room: Option<(&str, &str)>,
        enabled: bool,
        live: &dyn Fn(&str) -> bool,
        reaches: &dyn Fn(&str) -> bool,
    ) {
        if self.status(enabled) != "on" {
            return;
        }
        if self
            .state()
            .offer(notification, seq, room, live, reaches, now_ms())
        {
            self.wake.notify_one();
        }
    }

    /// Tries every push that is due, one at a time.
    pub async fn drain(
        &self,
        enabled: bool,
        live: &(dyn Fn(&str) -> bool + Sync),
    ) -> io::Result<()> {
        loop {
            let now = now_ms();
            let Some(job) = self.state().next_due(now) else {
                return Ok(());
            };
            let via_installation = self.relay.access().is_some();
            let prepared =
                self.state()
                    .prepare(&job, enabled, via_installation, live(&job.key), now);
            let attempt = match prepared {
                Ok(attempt) => attempt,
                Err(outcome) => {
                    self.state().requeue(job, outcome, now_ms());
                    continue;
                }
            };
            let mut answer = self.relay.post(SEND_PATH, &attempt.send).await;
            if let Some(found) = &answer
                && found.status == 404
                && found.code.as_deref() == Some(UNKNOWN_DEVICE)
                && self
                    .relay
                    .post(REGISTER_PATH, &attempt.register)
                    .await
                    .is_some_and(|registered| registered.status < 300)
            {
                let wanted = self.state().still_wanted(&job);
                if let Err(outcome) = wanted {
                    self.state().requeue(job, outcome, now_ms());
                    continue;
                }
                answer = self.relay.post(SEND_PATH, &attempt.send).await;
            }
            self.state().settle(job, answer.as_ref(), now)?;
        }
    }

    /// Forgets each phone that is revoked or whose session ends, until the service is dropped.
    pub async fn forget_gone(self: Arc<Self>) {
        let mut gone = gone_channel().subscribe();
        loop {
            match gone.recv().await {
                Ok(key) => {
                    if let Err(error) = self.remove(&key).await {
                        eprintln!("[phone-push] could not forget a phone: {}", error.kind());
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            }
        }
    }

    /// Drains whenever a push is queued or a retry falls due, until the service is dropped.
    pub async fn run(
        self: Arc<Self>,
        enabled: impl Fn() -> bool + Send + Sync,
        live: impl Fn(&str) -> bool + Send + Sync,
    ) {
        loop {
            if let Err(error) = self.drain(enabled(), &live).await {
                eprintln!(
                    "[phone-push] could not save the phone registrations: {}",
                    error.kind()
                );
            }
            let wake = self.state().next_wake();
            match wake {
                Some(at) => {
                    let wait = std::time::Duration::from_millis(at.saturating_sub(now_ms()));
                    let _ = tokio::time::timeout(wait, self.wake.notified()).await;
                }
                None => self.wake.notified().await,
            }
        }
    }
}

#[cfg(test)]
mod tests;
