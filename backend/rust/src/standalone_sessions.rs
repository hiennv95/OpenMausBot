//! Standalone server pairing and sessions.
//!
//! Separate authority from the Companion device registry: this store owns
//! `sessions.json` in the data directory, while the Companion owns
//! `devices.json` in the companion directory. The two never share state.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

use axum::Json;
use axum::body::to_bytes;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::desktop::Desktop;
use crate::protocol::AppState;

#[derive(Clone, Copy)]
pub(super) struct PeerAddress(SocketAddr);

impl
    axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, tokio::net::TcpListener>>
    for PeerAddress
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, tokio::net::TcpListener>) -> Self {
        Self(*stream.remote_addr())
    }
}

#[cfg(feature = "companion-direct")]
impl<L>
    axum::extract::connect_info::Connected<
        axum::serve::IncomingStream<'_, omb_backend::write_deadline::DeadlineListener<L>>,
    > for PeerAddress
where
    L: axum::serve::Listener<Addr = SocketAddr>,
{
    fn connect_info(
        stream: axum::serve::IncomingStream<'_, omb_backend::write_deadline::DeadlineListener<L>>,
    ) -> Self {
        Self(*stream.remote_addr())
    }
}

const PAIRING_CODE_ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
const PAIRING_CODE_LENGTH: usize = 12;
const CREDENTIAL_PREFIX: &str = "omb_pair_";
const SESSION_PREFIX: &str = "omb_sess_";
const PAIRING_CODE_TTL_MS: u64 = 10 * 60_000;
const PAIRING_CODE_MAX_TTL_MS: u64 = 24 * 3_600_000;
const EXCHANGE_REPLAY_MS: u64 = 60_000;
const LOCKOUT_FAILURES: u32 = 5;
const LOCKOUT_WINDOW_MS: u64 = 5 * 60_000;
const LOCKOUT_MS: u64 = 5 * 60_000;
const LAST_SEEN_WRITE_MS: u64 = 60_000;
const ENDED_KEEP_MS: u64 = 30 * 24 * 3_600_000;
const ENDED_MAX: usize = 10_000;
const BODY_LIMIT: usize = 1_000_000;

fn system_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|age| age.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

fn days_ms(value: Option<String>, fallback_days: u64) -> u64 {
    let days = value
        .as_deref()
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|days| (1..=3650).contains(days))
        .unwrap_or(fallback_days);
    days * 24 * 60 * 60_000
}

fn utc_clock(at_ms: u64) -> String {
    let day_ms = (at_ms / 1000) % 86_400;
    format!("{:02}:{:02} UTC", day_ms / 3600, (day_ms % 3600) / 60)
}

fn random_bytes<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(bytes)
}

fn generate_pairing_code() -> io::Result<String> {
    Ok(random_bytes::<PAIRING_CODE_LENGTH>()?
        .into_iter()
        .map(|byte| PAIRING_CODE_ALPHABET[usize::from(byte) % PAIRING_CODE_ALPHABET.len()] as char)
        .collect())
}

fn generate_credential() -> io::Result<String> {
    Ok(format!(
        "{CREDENTIAL_PREFIX}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random_bytes::<32>()?)
    ))
}

fn generate_token() -> io::Result<String> {
    Ok(format!(
        "{SESSION_PREFIX}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random_bytes::<32>()?)
    ))
}

fn sha_hex(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn same_digest(left: &str, right: &str) -> bool {
    let (Ok(left), Ok(right)) = (hex_decode(left), hex_decode(right)) else {
        return false;
    };
    bool::from(left.ct_eq(&right))
}

fn hex_decode(value: &str) -> Result<[u8; 32], ()> {
    if value.len() != 64 {
        return Err(());
    }
    let mut bytes = [0; 32];
    let (chunks, _) = value.as_bytes().as_chunks::<2>();
    for (index, pair) in chunks.iter().enumerate() {
        let hi = char::from(pair[0]).to_digit(16).ok_or(())?;
        let lo = char::from(pair[1]).to_digit(16).ok_or(())?;
        bytes[index] = ((hi << 4) | lo) as u8;
    }
    Ok(bytes)
}

pub(super) fn normalize_pairing_code(value: &str) -> String {
    value
        .to_uppercase()
        .bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|byte| match byte {
            b'0' => b'O',
            b'1' => b'I',
            other => other,
        })
        .map(char::from)
        .collect()
}

fn format_pairing_code(code: &str) -> String {
    let normalized = normalize_pairing_code(code);
    normalized
        .as_bytes()
        .chunks(4)
        .map(|chunk| {
            chunk
                .iter()
                .map(|byte| char::from(*byte))
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("-")
}

fn is_word(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn is_installation(value: &str) -> bool {
    value.len() == 26
        && value.starts_with("mbx_")
        && value[4..]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn device_label(value: &str) -> String {
    value
        .chars()
        .filter(|ch| {
            !ch.is_control()
                && !matches!(
                    ch,
                    '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

fn truncate_utf16(value: &str, units: usize) -> &str {
    let mut used = 0;
    for (index, ch) in value.char_indices() {
        used += ch.len_utf16();
        if used > units {
            return &value[..index];
        }
    }
    value
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum DeviceKind {
    Phone,
    Laptop,
    Desktop,
}

fn phone_label(name: &str) -> bool {
    let lower = name.to_lowercase();
    [
        "iphone",
        "ipad",
        "android",
        "pixel",
        "galaxy",
        "phone",
        "xiaomi",
        "redmi",
        "poco",
        "oneplus",
        "oppo",
        "vivo",
        "huawei",
        "honor",
        "motorola",
        "moto",
        "realme",
        "nokia",
        "xperia",
        "fairphone",
        "zenfone",
    ]
    .iter()
    .any(|mark| lower.contains(mark))
        || {
            let trimmed = lower.trim();
            let android_model = trimmed.len() <= 16
                && (trimmed.starts_with("sm-")
                    || trimmed.starts_with("cph")
                    || trimmed.starts_with("rmx")
                    || trimmed.starts_with("xt"));
            android_model
                || (trimmed.starts_with('m')
                    && trimmed.len() >= 5
                    && trimmed[1..]
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric()))
        }
}

fn mini_label(name: &str) -> bool {
    let lower = name.to_lowercase();
    ["mac mini", "mac studio", "imac", "desktop", "nuc"]
        .iter()
        .any(|mark| lower.contains(mark))
}

fn infer_device_kind(platform: Option<&str>, user_agent: Option<&str>, label: &str) -> DeviceKind {
    match platform {
        Some("ios" | "android") => return DeviceKind::Phone,
        Some("darwin" | "win32" | "linux") => {
            return if platform == Some("darwin") && mini_label(label) {
                DeviceKind::Desktop
            } else {
                DeviceKind::Laptop
            };
        }
        _ => {}
    }
    let agent = user_agent.unwrap_or("");
    if agent.contains("okhttp") || agent.contains("Dalvik") {
        return DeviceKind::Phone;
    }
    if agent.contains("iPhone") || agent.contains("iPad") || agent.contains("Android") {
        return DeviceKind::Phone;
    }
    if agent.contains("Windows") || agent.contains("Linux") || agent.contains("CrOS") {
        return DeviceKind::Laptop;
    }
    if agent.contains("Mac OS X") {
        return DeviceKind::Laptop;
    }
    if phone_label(label) {
        return DeviceKind::Phone;
    }
    if mini_label(label) {
        return DeviceKind::Desktop;
    }
    DeviceKind::Laptop
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Scope {
    Admin,
    Client,
}

#[derive(Clone, Serialize)]
struct StoredSession {
    id: String,
    #[serde(rename = "tokenHash")]
    token_hash: String,
    label: String,
    scopes: Vec<Scope>,
    #[serde(rename = "createdAt")]
    created_at: u64,
    #[serde(rename = "lastSeenAt")]
    last_seen_at: u64,
    #[serde(rename = "expiresAt")]
    expires_at: u64,
    #[serde(rename = "deviceKind", skip_serializing_if = "Option::is_none")]
    device_kind: Option<DeviceKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    installation: Option<String>,
    #[serde(rename = "token", skip_serializing_if = "Option::is_none")]
    access_token: Option<bool>,
    #[serde(rename = "cookieOnly", skip_serializing_if = "Option::is_none")]
    cookie_only: Option<bool>,
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
}

#[derive(Clone)]
struct Pairing {
    id: String,
    code_hash: String,
    credential_hash: String,
    scopes: Vec<Scope>,
    label: String,
    created_at: u64,
    expires_at: u64,
    token_ttl_ms: Option<u64>,
    installation: Option<String>,
    email: Option<String>,
    browser: bool,
}

struct Replay {
    code_hash: String,
    attempt_id: String,
    browser: bool,
    token: String,
    session: PublicSession,
    expires_at: u64,
    sync_pending: bool,
}

#[derive(Default)]
struct FailureEntry {
    count: u32,
    window_start: u64,
    locked_until: u64,
}

#[derive(Clone, Debug, Serialize)]
struct PublicSession {
    id: String,
    label: String,
    scopes: Vec<Scope>,
    #[serde(rename = "createdAt")]
    created_at: u64,
    #[serde(rename = "lastSeenAt")]
    last_seen_at: u64,
    #[serde(rename = "expiresAt")]
    expires_at: u64,
    #[serde(rename = "deviceKind", skip_serializing_if = "Option::is_none")]
    device_kind: Option<DeviceKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    installation: Option<String>,
    #[serde(rename = "token", skip_serializing_if = "Option::is_none")]
    access_token: Option<bool>,
    #[serde(rename = "pairedAgainAt", skip_serializing_if = "Option::is_none")]
    paired_again_at: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionEnd {
    Expired,
    RoleChanged,
    Revoked,
    InstallationRemoved,
    TeamLeft,
}

impl SessionEnd {
    fn code(self) -> &'static str {
        match self {
            Self::Expired => "session_expired",
            Self::RoleChanged => "session_role_changed",
            Self::Revoked => "session_revoked",
            Self::InstallationRemoved => "installation_removed",
            Self::TeamLeft => "team_left",
        }
    }
}

const STREAM_TICKET_TTL_MS: u64 = 5 * 60_000;
const STREAM_TICKETS_PER_SESSION: usize = 5;

struct StreamTicket {
    digest: String,
    expires_at: u64,
    grant: SessionRead,
}

struct SessionStore {
    path: PathBuf,
    sessions: Vec<StoredSession>,
    pairings: Vec<Pairing>,
    tickets: VecDeque<StreamTicket>,
    replays: Vec<Replay>,
    code_failures: HashMap<String, FailureEntry>,
    ended: VecDeque<(String, SessionEnd, u64)>,
    removals: Vec<Value>,
    now: fn() -> u64,
    session_ttl_ms: u64,
    session_max_ms: u64,
    revisions: watch::Sender<u64>,
    #[cfg(test)]
    fail_directory_sync: bool,
}

struct OpenedPairing {
    id: String,
    code: String,
    credential: String,
    expires_at: u64,
}

#[derive(Debug)]
enum OpenRefusal {
    InstallationRemoved,
    Storage,
}

struct PairingRequest {
    label: String,
    scopes: Option<Vec<Scope>>,
    ttl_ms: Option<u64>,
    token_ttl_ms: Option<u64>,
    installation: Option<String>,
    renewal: bool,
}

struct ExchangeResult {
    token: String,
    session: PublicSession,
}

#[derive(Debug)]
enum ExchangeRefusal {
    BadInput {
        status: StatusCode,
        code: &'static str,
        error: String,
        error_key: Option<&'static str>,
    },
    WrongCode,
    Locked {
        retry_after_ms: u64,
    },
    Storage,
}

impl SessionStore {
    fn open(dir: &Path) -> io::Result<Self> {
        let mut store = Self {
            path: dir.join("sessions.json"),
            sessions: Vec::new(),
            pairings: Vec::new(),
            tickets: VecDeque::new(),
            replays: Vec::new(),
            code_failures: HashMap::new(),
            ended: VecDeque::new(),
            removals: Vec::new(),
            now: system_now_ms,
            session_ttl_ms: days_ms(std::env::var("OMB_SESSION_TTL_DAYS").ok(), 30),
            session_max_ms: days_ms(std::env::var("OMB_SESSION_MAX_DAYS").ok(), 180),
            revisions: watch::channel(0).0,
            #[cfg(test)]
            fail_directory_sync: false,
        };
        store.load()?;
        Ok(store)
    }

    fn load(&mut self) -> io::Result<()> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid session registry");
        let file: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if file.get("version").and_then(Value::as_u64) != Some(1) {
            return Err(invalid());
        }
        let sessions = file
            .get("sessions")
            .and_then(Value::as_array)
            .ok_or_else(invalid)?;
        let mut loaded = Vec::with_capacity(sessions.len());
        for row in sessions {
            let record = read_session_row(row).ok_or_else(invalid)?;
            loaded.push(record);
        }
        self.sessions = loaded;
        if ["ended", "removedInstallations"]
            .iter()
            .any(|key| file.get(*key).is_some_and(|value| !value.is_array()))
        {
            return Err(invalid());
        }
        if let Some(ended) = file.get("ended").and_then(Value::as_array) {
            for row in ended {
                let (Some(hash), Some(reason), Some(at)) = (
                    row.get("tokenHash").and_then(Value::as_str),
                    row.get("reason").and_then(Value::as_str),
                    row.get("at").and_then(Value::as_u64),
                ) else {
                    return Err(invalid());
                };
                let reason = match reason {
                    "session_expired" => SessionEnd::Expired,
                    "session_role_changed" => SessionEnd::RoleChanged,
                    "session_revoked" => SessionEnd::Revoked,
                    "installation_removed" => SessionEnd::InstallationRemoved,
                    "team_left" => SessionEnd::TeamLeft,
                    _ => return Err(invalid()),
                };
                if hash.len() != 64 {
                    return Err(invalid());
                }
                self.ended.push_back((hash.to_owned(), reason, at));
            }
        }
        if let Some(removals) = file.get("removedInstallations").and_then(Value::as_array) {
            for row in removals {
                if !row
                    .get("installation")
                    .and_then(Value::as_str)
                    .is_some_and(is_installation)
                    || row.get("at").and_then(Value::as_u64).is_none()
                    || row.get("email").is_some_and(|email| {
                        !email
                            .as_str()
                            .is_some_and(|email| (3..=254).contains(&email.len()))
                    })
                    || row.get("except").is_some_and(|except| {
                        !except.as_array().is_some_and(|except| {
                            except.len() <= 100
                                && except.iter().all(|email| {
                                    email
                                        .as_str()
                                        .is_some_and(|email| (3..=254).contains(&email.len()))
                                })
                        })
                    })
                {
                    return Err(invalid());
                }
                self.removals.push(row.clone());
            }
        }
        Ok(())
    }

    fn persist(&self) -> io::Result<()> {
        self.persist_record(&mut false)
    }

    fn persist_record(&self, published: &mut bool) -> io::Result<()> {
        let directory = self.path.parent().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "session store has no parent")
        })?;
        let mut staged = tempfile::NamedTempFile::new_in(directory)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            staged
                .as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        let file = json!({
            "version": 1,
            "sessions": self.sessions,
            "ended": self
                .ended
                .iter()
                .map(|(hash, reason, at)| json!({
                    "tokenHash": hash,
                    "reason": reason.code(),
                    "at": at,
                }))
                .collect::<Vec<_>>(),
            "removedInstallations": self.removals,
        });
        serde_json::to_writer_pretty(staged.as_file_mut(), &file)?;
        use std::io::Write;
        writeln!(staged.as_file_mut())?;
        staged.as_file().sync_all()?;
        staged.persist(&self.path)?;
        *published = true;
        self.revisions
            .send_modify(|revision| *revision = revision.wrapping_add(1));
        self.sync_directory(directory)
    }

    fn sync_directory(&self, directory: &Path) -> io::Result<()> {
        #[cfg(test)]
        if self.fail_directory_sync {
            return Err(io::Error::other("session store directory sync failed"));
        }
        #[cfg(unix)]
        {
            std::fs::File::open(directory)?.sync_all()?;
        }
        Ok(())
    }

    fn prune(&mut self) {
        let now = (self.now)();
        self.pairings.retain(|pairing| pairing.expires_at > now);
        self.replays.retain(|replay| replay.expires_at > now);
        self.code_failures.retain(|_, entry| {
            entry.locked_until > now || now.saturating_sub(entry.window_start) <= LOCKOUT_WINDOW_MS
        });
        while self.ended.len() > ENDED_MAX {
            self.ended.pop_front();
        }
        self.ended
            .retain(|(_, _, at)| now.saturating_sub(*at) < ENDED_KEEP_MS);
        let expired: Vec<StoredSession> = self
            .sessions
            .iter()
            .filter(|session| session.expires_at <= now)
            .cloned()
            .collect();
        if expired.is_empty() {
            return;
        }
        self.sessions.retain(|session| session.expires_at > now);
        for session in &expired {
            self.record_end(&session.token_hash, SessionEnd::Expired);
        }
        if self.persist().is_err() {
            eprintln!("could not persist session pruning");
        }
        for session in &expired {
            omb_backend::phone_push::phone_gone(format!("session:{}", session.id));
        }
    }

    fn record_end(&mut self, token_hash: &str, reason: SessionEnd) {
        self.ended.retain(|(hash, _, _)| hash != token_hash);
        self.ended
            .push_back((token_hash.to_owned(), reason, (self.now)()));
        while self.ended.len() > ENDED_MAX {
            self.ended.pop_front();
        }
    }

    fn open_pairing(&mut self, input: PairingRequest) -> Result<OpenedPairing, OpenRefusal> {
        self.prune();
        if let Some(installation) = &input.installation
            && self.removals.iter().any(|removed| {
                removed["installation"] == *installation && removed.get("email").is_none()
            })
        {
            if input.renewal {
                return Err(OpenRefusal::InstallationRemoved);
            }
            self.removals.retain(|removed| {
                removed["installation"] != *installation || removed.get("email").is_some()
            });
        }
        let now = (self.now)();
        let scopes = match input.scopes {
            Some(scopes) if !scopes.is_empty() => {
                let mut unique = Vec::new();
                for scope in scopes {
                    if !unique.contains(&scope) {
                        unique.push(scope);
                    }
                }
                unique
            }
            _ => vec![Scope::Admin, Scope::Client],
        };
        let code = generate_pairing_code().map_err(|_| OpenRefusal::Storage)?;
        let credential = generate_credential().map_err(|_| OpenRefusal::Storage)?;
        let pairing = Pairing {
            id: uuid::Uuid::new_v4().to_string(),
            code_hash: sha_hex(&code),
            credential_hash: sha_hex(&credential),
            scopes,
            label: truncate_utf16(input.label.trim(), 80).to_owned(),
            created_at: now,
            expires_at: now + input.ttl_ms.unwrap_or(PAIRING_CODE_TTL_MS),
            token_ttl_ms: input.token_ttl_ms,
            installation: input.installation,
            email: None,
            browser: false,
        };
        let opened = OpenedPairing {
            id: pairing.id.clone(),
            code,
            credential,
            expires_at: pairing.expires_at,
        };
        self.pairings.push(pairing);
        Ok(opened)
    }

    fn open_pairings(&mut self) -> Vec<PublicPairing> {
        self.prune();
        self.pairings
            .iter()
            .map(|pairing| PublicPairing {
                id: pairing.id.clone(),
                label: pairing.label.clone(),
                scopes: pairing.scopes.clone(),
                created_at: pairing.created_at,
                expires_at: pairing.expires_at,
            })
            .collect()
    }

    fn preview(&mut self, credential: &str) -> Option<u64> {
        self.prune();
        if !credential.starts_with(CREDENTIAL_PREFIX) {
            return None;
        }
        let presented = sha_hex(credential);
        self.pairings.iter().find_map(|pairing| {
            (pairing.browser && same_digest(&pairing.credential_hash, &presented))
                .then_some(pairing.expires_at)
        })
    }

    fn cancel_pairing(&mut self, id: &str) -> bool {
        let before = self.pairings.len();
        self.pairings.retain(|pairing| pairing.id != id);
        self.pairings.len() != before
    }

    fn exchange(&mut self, input: ExchangeInput) -> Result<ExchangeResult, ExchangeRefusal> {
        self.exchange_with_cookie(input, None)
    }

    fn exchange_with_cookie(
        &mut self,
        input: ExchangeInput,
        previous_cookie: Option<&str>,
    ) -> Result<ExchangeResult, ExchangeRefusal> {
        self.prune();
        let now = (self.now)();
        let read = read_pairing_input(&input.code);
        if let PairingInput::Wrong(Problem::Email) = read {
            return Err(ExchangeRefusal::BadInput {
                status: StatusCode::BAD_REQUEST,
                code: "pairing_email_code",
                error: "That's a sign-in code from an email. Pairing needs a 12-character code like 7KQ2-M9XD-H4TP.".into(),
                error_key: Some("serverError.pair.emailCode"),
            });
        }
        if let PairingInput::Wrong(Problem::OldCode) = read {
            return Err(ExchangeRefusal::BadInput {
                status: StatusCode::BAD_REQUEST,
                code: "pairing_old_code",
                error: "That code is for the phone app. Pairing here needs a 12-character code like 7KQ2-M9XD-H4TP, made in Settings → Devices on the computer or server you are connecting to.".into(),
                error_key: Some("serverError.pair.oldCodeDevices"),
            });
        }
        if let PairingInput::Wrong(Problem::ScriptKey) = read {
            return Err(ExchangeRefusal::BadInput {
                status: StatusCode::BAD_REQUEST,
                code: "pairing_script_key",
                error: "That's a script key. Pairing needs a pairing code.".into(),
                error_key: Some("serverError.pair.scriptKey"),
            });
        }
        let normalized = normalize_pairing_code(&input.code);
        let presented = sha_hex(match &read {
            PairingInput::Credential(credential) => credential,
            PairingInput::Code(code) => code,
            _ => &normalized,
        });
        if let Some(index) = input.attempt_id.as_ref().and_then(|attempt| {
            self.replays.iter().position(|replay| {
                replay.attempt_id == *attempt
                    && replay.browser == input.browser
                    && same_digest(&replay.code_hash, &presented)
                    && self
                        .sessions
                        .iter()
                        .any(|record| record.id == replay.session.id)
            })
        }) {
            if self.replays[index].sync_pending {
                let directory = self.path.parent().ok_or(ExchangeRefusal::Storage)?;
                self.sync_directory(directory)
                    .map_err(|_| ExchangeRefusal::Storage)?;
                self.replays[index].sync_pending = false;
            }
            let replay = &self.replays[index];
            return Ok(ExchangeResult {
                token: replay.token.clone(),
                session: replay.session.clone(),
            });
        }
        let unnamed = unnamed_source(&input.source);
        if !unnamed && self.locked(&input.source) {
            let retry_after_ms = self.retry_after_ms(&input.source);
            return Err(ExchangeRefusal::Locked { retry_after_ms });
        }
        let index = self.pairings.iter().position(|pairing| {
            (pairing.browser == input.browser)
                && (same_digest(&pairing.credential_hash, &presented)
                    || (!pairing.browser && same_digest(&pairing.code_hash, &presented)))
                && pairing.installation.as_deref() == input.installation.as_deref()
        });
        let Some(index) = index else {
            if unnamed {
                self.wrong_from_unnamed();
            } else {
                self.record_failure(&input.source);
            }
            return Err(ExchangeRefusal::WrongCode);
        };
        let pairing = &self.pairings[index];
        if let Some(installation) = &pairing.installation
            && self.removals.iter().any(|removed| {
                removed["installation"] == *installation && removed.get("email").is_none()
            })
        {
            self.pairings.remove(index);
            self.code_failures.remove(&input.source);
            return Err(ExchangeRefusal::BadInput {
                status: StatusCode::FORBIDDEN,
                code: "installation_removed",
                error: "unauthorized: this copy of MausBot was removed from this place; connect it again from the app".into(),
                error_key: Some("serverError.auth.installationRemoved"),
            });
        }
        let token = generate_token().map_err(|_| ExchangeRefusal::Storage)?;
        let fallback = fallback_label(input.user_agent.as_deref());
        let name = [
            input.label.as_str(),
            pairing.label.as_str(),
            fallback.as_str(),
        ]
        .iter()
        .map(|value| device_label(value))
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| "Unnamed device".to_owned());
        let label = truncate_utf16(&name, 80).to_owned();
        let kind = infer_device_kind(
            input.platform.as_deref(),
            input.user_agent.as_deref(),
            &label,
        );
        let browser_session = pairing.browser && input.browser;
        let mut record = StoredSession {
            id: uuid::Uuid::new_v4().to_string(),
            token_hash: sha_hex(&token),
            label: label.clone(),
            scopes: pairing.scopes.clone(),
            created_at: now,
            last_seen_at: now,
            expires_at: now
                + pairing
                    .token_ttl_ms
                    .map(|ttl| ttl.min(self.session_max_ms))
                    .unwrap_or(self.session_ttl_ms)
                    .min(self.session_max_ms),
            device_kind: Some(kind),
            installation: pairing.installation.clone(),
            access_token: pairing.token_ttl_ms.map(|_| true),
            cookie_only: browser_session.then_some(true),
            extra: serde_json::Map::new(),
        };
        let session = public_session(&record, false);
        let previous = previous_cookie.map(sha_hex).and_then(|hash| {
            self.sessions
                .iter()
                .position(|row| local_session(row) && same_digest(&row.token_hash, &hash))
        });
        let replaced = previous.map(|previous| {
            let row = self.sessions.remove(previous);
            let ended = self.ended.clone();
            self.record_end(&row.token_hash, SessionEnd::Revoked);
            record.extra.insert("pairedAgainAt".into(), json!(now));
            (previous, row, ended)
        });
        self.sessions.push(record);
        let mut published = false;
        let persisted = self.persist_record(&mut published);
        if !published {
            self.sessions.pop();
            if let Some((previous, row, ended)) = replaced {
                self.sessions.insert(previous, row);
                self.ended = ended;
            }
            return Err(ExchangeRefusal::Storage);
        }
        if let Some((_, row, _)) = &replaced {
            omb_backend::phone_push::phone_gone(format!("session:{}", row.id));
        }
        self.pairings.remove(index);
        self.code_failures.remove(&input.source);
        let result = ExchangeResult { token, session };
        if let Some(attempt) = input.attempt_id {
            self.replays.push(Replay {
                code_hash: presented,
                attempt_id: attempt,
                browser: input.browser,
                token: result.token.clone(),
                session: result.session.clone(),
                expires_at: now + EXCHANGE_REPLAY_MS,
                sync_pending: persisted.is_err(),
            });
        }
        persisted.map_err(|_| ExchangeRefusal::Storage)?;
        Ok(result)
    }

    fn locked(&self, source: &str) -> bool {
        self.code_failures
            .get(source)
            .is_some_and(|entry| entry.locked_until > (self.now)())
    }

    fn retry_after_ms(&self, source: &str) -> u64 {
        self.code_failures
            .get(source)
            .map(|entry| entry.locked_until.saturating_sub((self.now)()))
            .unwrap_or(0)
    }

    fn record_failure(&mut self, source: &str) {
        let now = (self.now)();
        let entry = self
            .code_failures
            .entry(source.to_owned())
            .or_insert_with(|| FailureEntry {
                window_start: now,
                ..FailureEntry::default()
            });
        if now.saturating_sub(entry.window_start) > LOCKOUT_WINDOW_MS {
            entry.count = 0;
            entry.window_start = now;
        }
        entry.count += 1;
        if entry.count >= LOCKOUT_FAILURES {
            entry.locked_until = now + LOCKOUT_MS;
            entry.count = 0;
            entry.window_start = now;
        }
    }

    fn wrong_from_unnamed(&mut self) {
        const UNNAMED: &str = "unnamed sources";
        self.record_failure(UNNAMED);
        let Some(entry) = self.code_failures.get(UNNAMED) else {
            return;
        };
        if entry.locked_until <= (self.now)() {
            return;
        }
        self.pairings.retain(|pairing: &Pairing| pairing.browser);
        self.code_failures.remove(UNNAMED);
    }

    fn has_other_people(&self) -> bool {
        let now = (self.now)();
        self.sessions.iter().any(|record| {
            record.expires_at > now
                && (record.extra.get("audience").and_then(Value::as_str) == Some("guest")
                    || !record.scopes.contains(&Scope::Admin)
                        && record.extra.get("audience").and_then(Value::as_str) != Some("own"))
        })
    }

    fn authenticate(&mut self, token: &str) -> Option<AuthenticatedSession> {
        self.authenticate_when(token, |_| true)
    }

    fn authenticate_when(
        &mut self,
        token: &str,
        renew: impl FnOnce(&AuthenticatedSession) -> bool,
    ) -> Option<AuthenticatedSession> {
        let now = (self.now)();
        let index = self
            .sessions
            .iter()
            .position(|session| same_digest(&session.token_hash, &sha_hex(token)))?;
        let record = self.sessions.get(index)?.clone();
        if record.expires_at <= now || !local_session(&record) {
            return None;
        }
        let authenticated = AuthenticatedSession {
            id: record.id.clone(),
            label: record.label.clone(),
            scopes: effective_scopes(&record),
            expires_at: record.expires_at,
            cookie_only: record.cookie_only.unwrap_or(false),
        };
        if !renew(&authenticated) {
            return Some(authenticated);
        }
        if now.saturating_sub(record.last_seen_at) >= LAST_SEEN_WRITE_MS {
            if let Some(stored) = self.sessions.get_mut(index) {
                stored.last_seen_at = now;
            }
            let _ = self.persist();
        }
        self.renew(&authenticated.id);
        self.sessions
            .iter()
            .find(|session| session.id == authenticated.id)
            .map(|record| AuthenticatedSession {
                expires_at: record.expires_at,
                ..authenticated
            })
    }

    fn renew(&mut self, id: &str) {
        let now = (self.now)();
        let Some(record) = self
            .sessions
            .iter()
            .find(|session| session.id == id)
            .cloned()
        else {
            return;
        };
        if record.expires_at <= now
            || record.access_token.unwrap_or(false)
            || record.extra.get("fixedTerm") == Some(&Value::Bool(true))
        {
            return;
        }
        if record.expires_at - now > self.session_ttl_ms / 2 {
            return;
        }
        let next =
            (now + self.session_ttl_ms).min(record.created_at.saturating_add(self.session_max_ms));
        if next <= record.expires_at {
            return;
        }
        if let Some(stored) = self.sessions.iter_mut().find(|session| session.id == id) {
            stored.expires_at = next;
            stored.last_seen_at = now;
        }
        let _ = self.persist();
    }

    fn is_live(&mut self, id: &str) -> bool {
        self.prune();
        self.sessions.iter().any(|session| session.id == id)
    }

    fn list(&mut self) -> Vec<PublicSession> {
        self.prune();
        self.sessions
            .iter()
            .map(|record| public_session(record, true))
            .collect()
    }

    fn remove_device(&mut self, id: &str) -> io::Result<bool> {
        self.revoke_session(id, true)
    }

    fn revoke_session(&mut self, id: &str, remove_installation: bool) -> io::Result<bool> {
        let Some(record) = self
            .sessions
            .iter()
            .find(|session| session.id == id)
            .cloned()
        else {
            return Ok(false);
        };
        let previous = (
            self.sessions.clone(),
            self.pairings.clone(),
            self.ended.clone(),
            self.removals.clone(),
        );
        let mut gone = Vec::new();
        if remove_installation && let Some(installation) = record.installation {
            let person = person_email(record.extra.get("email").and_then(Value::as_str));
            gone.extend(self.end_copy(&installation, person));
        } else {
            self.sessions.retain(|session| session.id != id);
            self.record_end(&record.token_hash, SessionEnd::Revoked);
            gone.push(record.id.clone());
        }
        let mut published = false;
        match self.persist_record(&mut published) {
            Ok(()) => {
                for id in gone {
                    omb_backend::phone_push::phone_gone(format!("session:{id}"));
                }
                Ok(true)
            }
            Err(error) => {
                if !published {
                    (self.sessions, self.pairings, self.ended, self.removals) = previous;
                }
                Err(error)
            }
        }
    }

    /// Ends every session and open code of one copy of MausBot (for one person, or for all when `person` is none) and
    /// records its removal; returns how many sessions ended.
    /// Ends the sessions and pairings of one installation (for one person when given) and returns the ended ids.
    fn end_copy(&mut self, installation: &str, person: Option<String>) -> Vec<String> {
        let mine = |email: Option<&str>| person.is_none() || person_email(email) == person;
        let ended: Vec<_> = self
            .sessions
            .iter()
            .filter(|session| {
                session.installation.as_deref() == Some(installation)
                    && mine(session.extra.get("email").and_then(Value::as_str))
            })
            .cloned()
            .collect();
        self.sessions
            .retain(|session| !ended.iter().any(|removed| removed.id == session.id));
        self.pairings.retain(|pairing| {
            pairing.installation.as_deref() != Some(installation) || !mine(pairing.email.as_deref())
        });
        for session in &ended {
            self.record_end(&session.token_hash, SessionEnd::InstallationRemoved);
        }
        self.removals.retain(|removed| {
            removed["installation"] != installation
                || person_email(removed.get("email").and_then(Value::as_str)) != person
        });
        let mut removed = json!({ "installation": installation, "at": (self.now)() });
        if let Some(person) = person {
            removed["email"] = json!(person);
        }
        self.removals.push(removed);
        if self.removals.len() > ENDED_MAX {
            self.removals.drain(..self.removals.len() - ENDED_MAX);
        }
        ended.into_iter().map(|session| session.id).collect()
    }

    fn revoke_installation(&mut self, installation: &str) -> io::Result<usize> {
        let previous = (
            self.sessions.clone(),
            self.pairings.clone(),
            self.ended.clone(),
            self.removals.clone(),
        );
        let ended = self.end_copy(installation, None);
        let mut published = false;
        match self.persist_record(&mut published) {
            Ok(()) => {
                for id in &ended {
                    omb_backend::phone_push::phone_gone(format!("session:{id}"));
                }
                Ok(ended.len())
            }
            Err(error) => {
                if !published {
                    (self.sessions, self.pairings, self.ended, self.removals) = previous;
                }
                Err(error)
            }
        }
    }

    /// MausBot's sign-in on this computer after the person allowed it: a code for the copy, redeemed at once.
    fn open_extension_session(
        &mut self,
        installation: &str,
        source: &str,
    ) -> Result<ExchangeResult, String> {
        let opened = self
            .open_pairing(PairingRequest {
                label: MAUSBOT_LABEL.into(),
                scopes: Some(vec![Scope::Admin, Scope::Client]),
                ttl_ms: None,
                token_ttl_ms: None,
                installation: Some(installation.to_owned()),
                renewal: false,
            })
            .map_err(|refusal| match refusal {
                OpenRefusal::InstallationRemoved => {
                    "this copy of MausBot was removed from this place".to_owned()
                }
                OpenRefusal::Storage => "the sign-in could not be saved".to_owned(),
            })?;
        self.exchange(ExchangeInput {
            code: opened.credential,
            label: MAUSBOT_LABEL.into(),
            source: source.to_owned(),
            user_agent: None,
            platform: None,
            installation: Some(installation.to_owned()),
            attempt_id: None,
            browser: false,
        })
        .map_err(|refusal| match refusal {
            ExchangeRefusal::BadInput { error, .. } => error,
            ExchangeRefusal::Locked { .. } => "too many wrong codes from this source".to_owned(),
            ExchangeRefusal::WrongCode | ExchangeRefusal::Storage => {
                "the sign-in could not be saved".to_owned()
            }
        })
    }

    fn session_end(&self, token: &str) -> &'static str {
        let hash = sha_hex(token);
        if let Some(record) = self
            .sessions
            .iter()
            .find(|session| same_digest(&session.token_hash, &hash))
        {
            return if record.expires_at <= (self.now)() {
                SessionEnd::Expired.code()
            } else {
                SessionEnd::Revoked.code()
            };
        }
        self.ended
            .iter()
            .find(|(digest, _, _)| same_digest(digest, &hash))
            .map(|(_, reason, _)| reason.code())
            .unwrap_or("session_unknown")
    }
}

#[derive(Serialize)]
struct PublicPairing {
    id: String,
    label: String,
    scopes: Vec<Scope>,
    #[serde(rename = "createdAt")]
    created_at: u64,
    #[serde(rename = "expiresAt")]
    expires_at: u64,
}

struct AuthenticatedSession {
    id: String,
    label: String,
    scopes: Vec<Scope>,
    expires_at: u64,
    cookie_only: bool,
}

#[derive(Clone)]
struct ExchangeInput {
    code: String,
    label: String,
    source: String,
    user_agent: Option<String>,
    platform: Option<String>,
    installation: Option<String>,
    attempt_id: Option<String>,
    browser: bool,
}

fn person_key(id: &str, email: Option<&str>) -> String {
    let basis = match person_email(email) {
        Some(email) => format!("email:{email}"),
        None => format!("session:{id}"),
    };
    let digest = Sha256::digest(basis.as_bytes());
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
    format!("p_{}", &encoded[..22])
}

fn person_email(email: Option<&str>) -> Option<String> {
    email
        .filter(|email| !email.is_empty())
        .map(|email| email.trim().to_lowercase())
}

fn local_session(record: &StoredSession) -> bool {
    ![
        "userId",
        "email",
        "membershipAuthority",
        "teamRole",
        "moveIn",
        "owner",
    ]
    .iter()
    .any(|field| record.extra.contains_key(*field))
}

fn effective_scopes(record: &StoredSession) -> Vec<Scope> {
    if record.installation.is_some()
        || record.extra.get("audience").and_then(Value::as_str) == Some("guest")
    {
        vec![Scope::Client]
    } else {
        record.scopes.clone()
    }
}

fn installation_group(installation: &str) -> String {
    let digest = Sha256::digest(format!("mausbot-group:{installation}:").as_bytes());
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
    format!("mbg_{}", &encoded[..22])
}

fn public_session(record: &StoredSession, listed: bool) -> PublicSession {
    PublicSession {
        id: record.id.clone(),
        label: record.label.clone(),
        scopes: effective_scopes(record),
        created_at: record.created_at,
        last_seen_at: record.last_seen_at,
        expires_at: record.expires_at,
        device_kind: record.device_kind,
        installation: record.installation.as_ref().map(|installation| {
            if listed {
                installation_group(installation)
            } else {
                installation.clone()
            }
        }),
        access_token: record.access_token,
        paired_again_at: record
            .extra
            .get("pairedAgainAt")
            .and_then(Value::as_u64)
            .filter(|at| *at > 0),
    }
}

fn read_session_row(row: &Value) -> Option<StoredSession> {
    let id = row.get("id")?.as_str().filter(|id| !id.is_empty())?;
    let token_hash = row
        .get("tokenHash")?
        .as_str()
        .filter(|hash| hash.len() == 64)?;
    let label = row
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let scopes = row.get("scopes")?.as_array()?;
    if scopes.is_empty() {
        return None;
    }
    let mut parsed_scopes = Vec::with_capacity(scopes.len());
    for scope in scopes {
        match scope.as_str() {
            Some("admin") => parsed_scopes.push(Scope::Admin),
            Some("client") => parsed_scopes.push(Scope::Client),
            _ => return None,
        }
    }
    Some(StoredSession {
        id: id.to_owned(),
        token_hash: token_hash.to_owned(),
        label,
        scopes: parsed_scopes,
        created_at: row.get("createdAt")?.as_u64()?,
        last_seen_at: row.get("lastSeenAt")?.as_u64()?,
        expires_at: row.get("expiresAt")?.as_u64()?,
        device_kind: match row.get("deviceKind").and_then(Value::as_str) {
            Some("phone") => Some(DeviceKind::Phone),
            Some("laptop") => Some(DeviceKind::Laptop),
            Some("desktop") => Some(DeviceKind::Desktop),
            Some(_) | None => None,
        },
        installation: row
            .get("installation")
            .and_then(Value::as_str)
            .filter(|installation| is_installation(installation))
            .map(str::to_owned),
        access_token: row
            .get("token")
            .and_then(Value::as_bool)
            .filter(|token| *token),
        cookie_only: row
            .get("cookieOnly")
            .and_then(Value::as_bool)
            .filter(|only| *only),
        extra: row
            .as_object()?
            .iter()
            .filter(|(key, _)| {
                ![
                    "id",
                    "tokenHash",
                    "label",
                    "scopes",
                    "createdAt",
                    "lastSeenAt",
                    "expiresAt",
                    "deviceKind",
                    "installation",
                    "token",
                    "cookieOnly",
                ]
                .contains(&key.as_str())
            })
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    })
}

fn has_scheme(value: &str) -> bool {
    let Some(end) = value.find("://") else {
        return false;
    };
    let mut chars = value[..end].chars();
    if !chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
    {
        return false;
    }
    value[..end]
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
}

fn read_pairing_input(raw: &str) -> PairingInput {
    let mut value = raw.trim().to_owned();
    if value.is_empty() {
        return PairingInput::Empty;
    }
    if has_scheme(&value) {
        match pairing_link_code(&value) {
            Some(carried) => value = carried.trim().to_owned(),
            None => return PairingInput::Wrong(Problem::NotACode),
        }
    }
    if value.starts_with(SESSION_PREFIX) {
        return PairingInput::Wrong(Problem::ScriptKey);
    }
    if let Some(credential) = value.strip_prefix(CREDENTIAL_PREFIX) {
        return if credential.len() == 43
            && credential
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            PairingInput::Credential(value)
        } else {
            PairingInput::Wrong(Problem::NotACode)
        };
    }
    let digits: String = value
        .bytes()
        .filter(|byte| *byte != b' ' && *byte != b'-')
        .map(char::from)
        .collect();
    if digits.len() == 8 && digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return PairingInput::Wrong(Problem::Email);
    }
    if digits.len() == 6 && digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return PairingInput::Wrong(Problem::OldCode);
    }
    let code = normalize_pairing_code(&value);
    if code.len() == PAIRING_CODE_LENGTH
        && code
            .bytes()
            .all(|byte| PAIRING_CODE_ALPHABET.contains(&byte))
    {
        return PairingInput::Code(code);
    }
    PairingInput::Wrong(Problem::NotACode)
}

fn pairing_link_code(raw: &str) -> Option<String> {
    if !raw.contains("://") {
        return None;
    }
    let (before_fragment, fragment) = match raw.split_once('#') {
        Some((before, fragment)) => (before, Some(fragment)),
        None => (raw, None),
    };
    for part in before_fragment.split(['?', '&']) {
        if let Some(value) = part
            .strip_prefix("token=")
            .or_else(|| part.strip_prefix("code="))
        {
            return Some(value.to_owned());
        }
    }
    if let Some(fragment) = fragment {
        for part in fragment.split('&') {
            if let Some(value) = part.strip_prefix("code=") {
                return Some(value.to_owned());
            }
        }
    }
    None
}

fn unnamed_source(source: &str) -> bool {
    source == "unknown"
        || source == "::1"
        || source.starts_with("127.")
        || source.starts_with("::ffff:127.")
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum SessionViewer {
    Admin,
    Client { email: Option<String> },
}

#[derive(Clone, PartialEq, Eq)]
struct ReadAuthority {
    token_hash: String,
    created_at: u64,
    scopes: Vec<Scope>,
    installation: Option<String>,
    cookie_only: Option<bool>,
    extra: serde_json::Map<String, Value>,
}

impl ReadAuthority {
    fn of(record: &StoredSession) -> Self {
        Self {
            token_hash: record.token_hash.clone(),
            created_at: record.created_at,
            scopes: effective_scopes(record),
            installation: record.installation.clone(),
            cookie_only: record.cookie_only,
            extra: record.extra.clone(),
        }
    }

    fn matches(&self, record: &StoredSession) -> bool {
        self.token_hash == record.token_hash
            && self.created_at == record.created_at
            && self.scopes == effective_scopes(record)
            && self.installation == record.installation
            && self.cookie_only == record.cookie_only
            && self.extra == record.extra
    }
}

#[cfg(feature = "companion-direct")]
/// What a signed-in caller is, for whoever records or checks who answered a card.
#[derive(Clone)]
pub(super) struct SessionCaller {
    pub(super) id: String,
    pub(super) label: String,
    pub(super) email: Option<String>,
    pub(super) user_id: Option<String>,
    pub(super) admin: bool,
    pub(super) person: String,
}

#[derive(Clone)]
pub(super) struct SessionRead {
    #[cfg(feature = "companion-direct")]
    label: String,
    renewal: Option<Box<HeaderValue>>,
    auth: Weak<StandaloneAuth>,
    id: String,
    authority: ReadAuthority,
    viewer: SessionViewer,
    changes: watch::Receiver<u64>,
    via_cookie: bool,
}

impl SessionRead {
    pub(super) fn apply_renewal(&self, response: &mut Response) {
        if let Some(cookie) = self.renewal.as_deref() {
            response
                .headers_mut()
                .entry(header::SET_COOKIE)
                .or_insert(cookie.clone());
        }
    }

    pub(super) fn require_own_page(&self, headers: &HeaderMap) -> Result<(), Box<Response>> {
        if self.authority.cookie_only == Some(true) && !proves_same_origin(headers) {
            return Err((StatusCode::FORBIDDEN, Json(json!({
                "error": "forbidden: this browser's session makes changes only from its own page",
                "errorKey": "serverError.auth.browserSessionOwnPage",
            }))).into_response().into());
        }
        Ok(())
    }

    pub(super) fn require_client(&self) -> Result<(), Box<Response>> {
        if self.authority.scopes.contains(&Scope::Client) {
            Ok(())
        } else {
            Err(scope_refusal_for("client").into())
        }
    }

    pub(super) fn viewer(&self) -> SessionViewer {
        self.viewer.clone()
    }

    pub(super) fn id(&self) -> &str {
        &self.id
    }

    pub(super) fn installation(&self) -> Option<&str> {
        self.authority.installation.as_deref()
    }

    pub(super) fn is_admin(&self) -> bool {
        self.authority.scopes.contains(&Scope::Admin)
    }

    pub(super) fn bearer(&self) -> bool {
        !self.via_cookie
    }

    #[cfg(feature = "companion-direct")]
    pub(super) fn via_cookie(&self) -> bool {
        self.via_cookie
    }

    pub(super) fn phone_id(&self) -> Option<&str> {
        (self.authority.cookie_only != Some(true)).then_some(&self.id)
    }

    pub(super) fn person(&self) -> Option<String> {
        None
    }

    pub(super) fn email(&self) -> Option<&str> {
        self.authority.extra.get("email").and_then(Value::as_str)
    }

    pub(super) fn person_key(&self) -> String {
        person_key(&self.id, self.email())
    }

    #[cfg(feature = "companion-direct")]
    pub(super) fn caller(&self) -> SessionCaller {
        SessionCaller {
            id: self.id.clone(),
            label: self.label.clone(),
            email: self.email().map(str::to_owned),
            user_id: self
                .authority
                .extra
                .get("userId")
                .and_then(Value::as_str)
                .map(str::to_owned),
            admin: self.authority.scopes.contains(&Scope::Admin),
            person: self.person_key(),
        }
    }

    pub(super) fn live(&self) -> Option<u64> {
        let auth = self.auth.upgrade()?;
        let store = auth.lock();
        let record = store.sessions.iter().find(|record| record.id == self.id)?;
        (record.expires_at > (store.now)() && self.authority.matches(record))
            .then_some(record.expires_at)
    }

    pub(super) fn changes(&self) -> watch::Receiver<u64> {
        self.changes.clone()
    }
}

pub(super) struct StandaloneAuth {
    desktop: Arc<Desktop>,
    store: Mutex<SessionStore>,
}

const LINK_USER: &str = "bot-link:";
const MAUSBOT_LABEL: &str = "MausBot (Chrome)";

impl StandaloneAuth {
    /// A sign-in for one computer's bot link alone, with the scopes of the admin phone that paired it (Node's
    /// `issue(auth, label, computerId)`). Returns the token, once, and the session's id.
    pub(super) fn issue_link(
        &self,
        label: &str,
        computer: &str,
        by: &SessionRead,
    ) -> io::Result<(String, String)> {
        let token = generate_token()?;
        let mut store = self.lock();
        let now = (store.now)();
        let lifetime = store.session_ttl_ms;
        let id = uuid::Uuid::new_v4().to_string();
        let mut extra = serde_json::Map::new();
        extra.insert(
            "userId".into(),
            json!(truncate_utf16(&format!("{LINK_USER}{computer}"), 200)),
        );
        store.sessions.push(StoredSession {
            id: id.clone(),
            token_hash: sha_hex(&token),
            label: device_label(label),
            scopes: by.authority.scopes.clone(),
            created_at: now,
            last_seen_at: now,
            expires_at: now + lifetime,
            device_kind: None,
            installation: None,
            access_token: None,
            cookie_only: None,
            extra,
        });
        if let Err(error) = store.persist() {
            store.sessions.retain(|session| session.id != id);
            return Err(error);
        }
        Ok((token, id))
    }

    /// The bot link's sign-in this request carries, by bearer or cookie. It reaches the link's own routes and nothing
    /// else: such a record never passes `local_session`, so no other route takes it for a sign-in.
    pub(super) fn link_session_of(&self, headers: &HeaderMap) -> Option<String> {
        let proofs = [
            bearer_token(headers),
            cookie_value(headers, self.desktop.cookie_name()),
        ];
        let store = self.lock();
        let now = (store.now)();
        proofs.into_iter().flatten().find_map(|proof| {
            let digest = sha_hex(proof);
            store
                .sessions
                .iter()
                .find(|session| {
                    same_digest(&session.token_hash, &digest)
                        && session.expires_at > now
                        && session
                            .extra
                            .get("userId")
                            .and_then(Value::as_str)
                            .is_some_and(|user| user.starts_with(LINK_USER))
                })
                .map(|session| session.id.clone())
        })
    }

    pub(super) fn revoke_link(&self, id: &str) -> io::Result<()> {
        self.lock().revoke_session(id, false).map(drop)
    }

    /// Opens MausBot's session for a copy the person allowed on this computer; the token leaves only here.
    pub(super) fn open_extension_session(
        &self,
        installation: &str,
        source: &str,
    ) -> Result<(String, Value), String> {
        let result = self.lock().open_extension_session(installation, source)?;
        let mut session =
            serde_json::to_value(&result.session).map_err(|error| error.to_string())?;
        // Pinned Node tells the extension the scopes recorded with the code; the gate narrows them when it is used.
        session["scopes"] = json!(["admin", "client"]);
        Ok((result.token, session))
    }

    /// Ends every session and code of one copy of MausBot and refuses its codes until a fresh sign-in.
    pub(super) fn revoke_installation(&self, installation: &str) -> io::Result<usize> {
        self.lock().revoke_installation(installation)
    }

    pub(super) fn has_other_people(&self) -> bool {
        self.lock().has_other_people()
    }

    /// Pinned Node's `sessions.list().some((session) => !session.scopes.includes("admin"))`.
    pub(super) fn has_session_without_admin(&self) -> bool {
        let store = self.lock();
        let now = (store.now)();
        store.sessions.iter().any(|record| {
            record.expires_at > now && !effective_scopes(record).contains(&Scope::Admin)
        })
    }

    pub(super) fn open(desktop: Arc<Desktop>, dir: &Path) -> io::Result<Self> {
        Ok(Self {
            desktop,
            store: Mutex::new(SessionStore::open(dir)?),
        })
    }

    pub(super) fn read_stream_session(
        self: &Arc<Self>,
        headers: &HeaderMap,
        ticket: &str,
    ) -> Result<SessionRead, Box<Response>> {
        let expired = || {
            Box::new(crate::protocol::refusal_response(
                crate::desktop::Refusal::UnknownTicket,
            ))
        };
        if has_session_bearer(headers) {
            let grant = self.read_session(headers)?.ok_or_else(expired)?;
            grant.require_client()?;
            return Ok(grant);
        }
        if ticket
            .strip_prefix("omb_tick_")
            .is_none_or(|encoded| encoded.len() != 32)
        {
            return Err(expired());
        }
        let digest = sha_hex(ticket);
        let mut store = self.lock();
        let now = (store.now)();
        store.tickets.retain(|entry| entry.expires_at > now);
        let index = store
            .tickets
            .iter()
            .position(|entry| same_digest(&entry.digest, &digest))
            .ok_or_else(expired)?;
        let mut grant = store.tickets.remove(index).ok_or_else(expired)?.grant;
        grant.via_cookie = false;
        store
            .sessions
            .iter()
            .any(|record| {
                record.id == grant.id && record.expires_at > now && grant.authority.matches(record)
            })
            .then_some(grant)
            .ok_or_else(expired)
    }

    fn write_session(
        self: &Arc<Self>,
        headers: &HeaderMap,
    ) -> Result<Option<SessionRead>, Box<Response>> {
        let Some(grant) = self.read_session(headers)? else {
            self.desktop
                .authorize_write(headers)
                .map_err(|refusal| Box::new(crate::protocol::refusal_response(refusal)))?;
            return Ok(None);
        };
        grant.require_client()?;
        grant.require_own_page(headers)?;
        Ok(Some(grant))
    }

    /// A paired phone or a browser's session holding the admin scope, asking to change something.
    pub(super) fn write_admin_session(
        self: &Arc<Self>,
        headers: &HeaderMap,
    ) -> Result<Option<SessionRead>, Box<Response>> {
        let grant = self.read_workspace_session(headers, true)?;
        if let Some(grant) = &grant {
            grant.require_own_page(headers)?;
        }
        Ok(grant)
    }

    pub(super) fn read_session(
        self: &Arc<Self>,
        headers: &HeaderMap,
    ) -> Result<Option<SessionRead>, Box<Response>> {
        self.read_session_for(headers, None, false)
    }

    pub(super) fn read_workspace_session(
        self: &Arc<Self>,
        headers: &HeaderMap,
        admin: bool,
    ) -> Result<Option<SessionRead>, Box<Response>> {
        self.read_session_for(headers, admin.then_some(Scope::Admin), true)
    }

    fn read_session_for(
        self: &Arc<Self>,
        headers: &HeaderMap,
        scope: Option<Scope>,
        refresh_cookie: bool,
    ) -> Result<Option<SessionRead>, Box<Response>> {
        let session_bearer = has_session_bearer(headers);
        let session_cookie = cookie_value(headers, self.desktop.cookie_name())
            .is_some_and(|value| !value.is_empty());
        if !session_bearer && !session_cookie {
            return Ok(None);
        }
        if session_bearer
            && !bearer_token(headers).is_some_and(|token| token.starts_with(SESSION_PREFIX))
        {
            return Err(session_end_body("session_unknown").into());
        }
        let caller = authenticate_caller_for(self, headers, &Method::GET, scope)?;
        let Caller::Session { id, via, .. } = caller else {
            return Err(session_end_body("session_unknown").into());
        };
        let proof = bearer_token(headers)
            .filter(|token| token.starts_with(SESSION_PREFIX))
            .or_else(|| cookie_value(headers, self.desktop.cookie_name()))
            .ok_or_else(|| Box::new(session_end_body("session_unknown")))?;
        let digest = sha_hex(proof);
        let store = self.lock();
        let record = store
            .sessions
            .iter()
            .find(|record| {
                record.id == id
                    && record.expires_at > (store.now)()
                    && local_session(record)
                    && same_digest(&record.token_hash, &digest)
                    && (!session_bearer || !record.cookie_only.unwrap_or(false))
            })
            .ok_or_else(|| Box::new(session_end_body("session_revoked")))?;
        let scopes = effective_scopes(record);
        let viewer = if scopes.contains(&Scope::Admin) {
            SessionViewer::Admin
        } else {
            SessionViewer::Client {
                email: person_email(record.extra.get("email").and_then(Value::as_str)),
            }
        };
        let renewal = if refresh_cookie && via == "cookie" {
            let seconds = record.expires_at.saturating_sub((store.now)()) / 1000;
            let secure =
                request_origin(headers).is_some_and(|origin| origin.starts_with("https://"));
            let serialized =
                serialize_cookie(self.desktop.cookie_name(), proof, seconds.max(1), secure);
            let mut value = HeaderValue::from_str(&serialized)
                .map_err(|_| Box::new(session_end_body("session_unknown")))?;
            value.set_sensitive(true);
            Some(Box::new(value))
        } else {
            None
        };
        Ok(Some(SessionRead {
            #[cfg(feature = "companion-direct")]
            label: record.label.clone(),
            renewal,
            auth: Arc::downgrade(self),
            id,
            authority: ReadAuthority::of(record),
            viewer,
            changes: store.revisions.subscribe(),
            via_cookie: via == "cookie",
        }))
    }

    #[cfg(test)]
    pub(super) fn read_test_session(
        desktop: Arc<Desktop>,
        directory: &Path,
    ) -> (Arc<Self>, String, String) {
        let mut store = SessionStore::open(directory).unwrap();
        let opened = store
            .open_pairing(PairingRequest {
                label: "read fixture".into(),
                scopes: Some(vec![Scope::Client]),
                ttl_ms: None,
                token_ttl_ms: None,
                installation: None,
                renewal: false,
            })
            .unwrap();
        let result = store
            .exchange(ExchangeInput {
                code: opened.credential,
                label: "read fixture".into(),
                source: "192.0.2.42".into(),
                user_agent: None,
                platform: None,
                installation: None,
                attempt_id: None,
                browser: false,
            })
            .unwrap();
        let auth = Arc::new(Self {
            desktop,
            store: Mutex::new(store),
        });
        (auth, result.token, result.session.id)
    }

    #[cfg(test)]
    pub(super) fn revoke_read_test_session(&self, id: &str) {
        assert!(self.lock().remove_device(id).unwrap());
    }

    fn environment_id(&self) -> &str {
        self.desktop.environment_id()
    }

    fn server_name(&self) -> String {
        crate::environment::label_for(
            std::env::var("OMB_ENVIRONMENT_LABEL").ok().as_deref(),
            std::env::var("OMB_SERVER_NAME").ok().as_deref(),
            &crate::environment::hostname(),
        )
    }

    pub(super) fn environment(&self) -> Value {
        crate::environment::desktop_descriptor(
            self.environment_id(),
            self.server_name(),
            crate::environment::platform_name(std::env::consts::OS),
            crate::environment::version_for(std::env::var("OMB_APP_VERSION").ok().as_deref()),
        )
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SessionStore> {
        self.store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

enum Caller {
    Loopback,
    Session {
        id: String,
        scopes: Vec<Scope>,
        via: &'static str,
        cookie_only: bool,
    },
}

impl Caller {
    fn admin(&self) -> bool {
        match self {
            Self::Loopback => true,
            Self::Session { scopes, .. } => scopes.contains(&Scope::Admin),
        }
    }
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.trim().split_once(char::is_whitespace)?;
    let token = token.trim();
    if scheme.eq_ignore_ascii_case("bearer") && !token.contains(char::is_whitespace) {
        Some(token)
    } else {
        None
    }
}

fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    // Node reads header bytes as Latin-1, so these are the bytes its trim() removes and a
    // byte outside ASCII in one cookie must not hide the rest of its field.
    fn trim(mut bytes: &[u8]) -> &[u8] {
        let space = |byte: u8| matches!(byte, b'\t'..=b'\r' | b' ' | 0xa0);
        while let [first, rest @ ..] = bytes
            && space(*first)
        {
            bytes = rest;
        }
        while let [rest @ .., last] = bytes
            && space(*last)
        {
            bytes = rest;
        }
        bytes
    }
    let value = headers
        .get_all(header::COOKIE)
        .iter()
        .flat_map(|value| value.as_bytes().split(|byte| *byte == b';'))
        .filter_map(|cookie| {
            let at = cookie.iter().position(|byte| *byte == b'=')?;
            (trim(&cookie[..at]) == name.as_bytes()).then(|| trim(&cookie[at + 1..]))
        })
        .next_back()?;
    std::str::from_utf8(value).ok()
}

fn header_text(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    headers.get(name)?.to_str().ok()
}

const X_FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");
const SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

fn request_origin(headers: &HeaderMap) -> Option<String> {
    let host = header_text(headers, header::HOST)?.trim();
    if host.is_empty() {
        return None;
    }
    let forwarded = header_text(headers, X_FORWARDED_PROTO)
        .and_then(|value| value.split(',').next())
        .map(str::trim)
        .map(str::to_lowercase);
    let proto = match forwarded.as_deref() {
        Some("https") | Some("http") => forwarded.unwrap_or_default(),
        _ => "http".to_owned(),
    };
    Some(format!("{}://{}", proto, host.to_lowercase()))
}

fn same_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = header_text(headers, header::ORIGIN) else {
        return true;
    };
    let (Some(own), origin) = (request_origin(headers), origin.trim().to_lowercase()) else {
        return false;
    };
    origin == own
}

/// An Origin header that names this server: the page a browser opened it from.
#[cfg(feature = "companion-direct")]
pub(super) fn from_own_page(headers: &HeaderMap) -> bool {
    headers.contains_key(header::ORIGIN) && same_origin(headers)
}

fn proves_same_origin(headers: &HeaderMap) -> bool {
    if let Some(origin) = header_text(headers, header::ORIGIN) {
        let (Some(own), origin) = (request_origin(headers), origin.trim().to_lowercase()) else {
            return false;
        };
        return origin == own;
    }
    header_text(headers, SEC_FETCH_SITE)
        .is_some_and(|site| site.trim().eq_ignore_ascii_case("same-origin"))
}

pub(super) fn request_source(request: &Request) -> String {
    request
        .extensions()
        .get::<ConnectInfo<PeerAddress>>()
        .map_or_else(|| "unknown".to_owned(), |peer| peer.0.0.ip().to_string())
}

fn session_end_body(code: &str) -> Response {
    let (error, key) = match code {
        "session_role_changed" => (
            "unauthorized: your role in this team changed; pair this device again",
            "serverError.auth.roleChanged",
        ),
        "installation_removed" => (
            "unauthorized: this copy of MausBot was removed from this place; connect it again from the app",
            "serverError.auth.installationRemoved",
        ),
        "team_left" => (
            "unauthorized: you are no longer in this team",
            "serverError.auth.teamLeft",
        ),
        _ => (
            "unauthorized: this session has expired or was revoked; pair this device again",
            "serverError.auth.sessionExpired",
        ),
    };
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "error": error, "errorKey": key, "code": code })),
    )
        .into_response()
}

fn scope_refusal() -> Response {
    scope_refusal_for("admin")
}

fn scope_refusal_for(scope: &str) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({
            "error": format!("forbidden: this session lacks the {scope} scope"),
            "errorKey": "serverError.auth.lacksScope",
            "errorParams": { "scope": scope },
        })),
    )
        .into_response()
}

fn no_route(method: &Method, path: &str) -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": format!("no route: {method} {path}") })),
    )
        .into_response()
}

fn has_session_bearer(headers: &HeaderMap) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split_once(char::is_whitespace)
                .is_some_and(|(scheme, token)| {
                    scheme.eq_ignore_ascii_case("bearer")
                        && token.trim_start().starts_with(SESSION_PREFIX)
                })
        })
}

fn authenticate_caller(
    auth: &StandaloneAuth,
    headers: &HeaderMap,
    method: &Method,
) -> Result<Caller, Box<Response>> {
    authenticate_caller_for(auth, headers, method, None)
}

fn authenticate_caller_for(
    auth: &StandaloneAuth,
    headers: &HeaderMap,
    method: &Method,
    scope: Option<Scope>,
) -> Result<Caller, Box<Response>> {
    let has_scope =
        |session: &AuthenticatedSession| scope.is_none_or(|scope| session.scopes.contains(&scope));
    if let Some(token) = bearer_token(headers)
        && token.starts_with(SESSION_PREFIX)
    {
        let mut store = auth.lock();
        return match store.authenticate_when(token, |session| {
            scope.is_none() || (!session.cookie_only && has_scope(session))
        }) {
            Some(session) if session.cookie_only => Err(Box::new((
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "error": "unauthorized: this session belongs to a browser; sign in with a pairing code",
                    "errorKey": "serverError.auth.browserSessionBearer",
                })),
            )
                .into_response())),
            Some(session) if !has_scope(&session) => Err(scope_refusal().into()),
            Some(session) => Ok(Caller::Session {
                id: session.id,
                scopes: session.scopes,
                via: "bearer",
                cookie_only: false,
            }),
            None => Err(Box::new(session_end_body(store.session_end(token)))),
        };
    }
    let cookie_name = auth.desktop.cookie_name().to_owned();
    if let Some(token) = cookie_value(headers, &cookie_name)
        && !token.is_empty()
    {
        let mut store = auth.lock();
        let end = store.session_end(token);
        return match store.authenticate_when(token, |session| {
            scope.is_none() || (same_origin(headers) && has_scope(session))
        }) {
            Some(session) => {
                if !same_origin(headers) {
                    return Err(Box::new(
                        (
                            StatusCode::FORBIDDEN,
                            Json(json!({
                                "error": "forbidden: cross-origin request",
                                "errorKey": "serverError.auth.crossOrigin",
                            })),
                        )
                            .into_response(),
                    ));
                }
                if !has_scope(&session) {
                    return Err(scope_refusal().into());
                }
                Ok(Caller::Session {
                    id: session.id,
                    scopes: session.scopes,
                    via: "cookie",
                    cookie_only: session.cookie_only,
                })
            }
            None => Err(Box::new(session_end_body(end))),
        };
    }
    if *method != Method::GET {
        auth.desktop
            .authorize_write(headers)
            .map_err(|refusal| Box::new(crate::protocol::refusal_response(refusal)))?;
    }
    match auth.desktop.authorize_read(headers) {
        Ok(_) => Ok(Caller::Loopback),
        Err(refusal) => Err(Box::new(crate::protocol::refusal_response(refusal))),
    }
}

fn fallback_label(user_agent: Option<&str>) -> String {
    let agent = user_agent.unwrap_or("");
    if agent.is_empty() {
        return "Unnamed device".to_owned();
    }
    let browser = if agent.contains("Edg/") {
        "Edge"
    } else if agent.contains("OPR/") {
        "Opera"
    } else if agent.contains("Chrome/") {
        "Chrome"
    } else if agent.contains("Firefox/") {
        "Firefox"
    } else if agent.contains("Safari/") {
        "Safari"
    } else if agent.contains("curl/") {
        "curl"
    } else {
        "Client"
    };
    let os = if agent.contains("iPhone") {
        "iPhone"
    } else if agent.contains("iPad") {
        "iPad"
    } else if agent.contains("Android") {
        "Android"
    } else if agent.contains("Mac OS X") {
        "Mac"
    } else if agent.contains("Windows") {
        "Windows"
    } else if agent.contains("Linux") {
        "Linux"
    } else {
        ""
    };
    if os.is_empty() {
        browser.to_owned()
    } else {
        format!("{browser} on {os}")
    }
}

fn is_json_content(headers: &HeaderMap) -> bool {
    let Some(value) = header_text(headers, header::CONTENT_TYPE) else {
        return false;
    };
    value
        .split(';')
        .next()
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
}

async fn read_json_body(request: Request) -> Result<Value, Box<Response>> {
    let body = match tokio::time::timeout(
        Duration::from_secs(15),
        to_bytes(request.into_body(), BODY_LIMIT + 1),
    )
    .await
    {
        Ok(Ok(body)) => body,
        Err(_) => {
            return Err((
                StatusCode::REQUEST_TIMEOUT,
                Json(json!({ "error": "request body timed out" })),
            )
                .into_response()
                .into());
        }
        Ok(Err(_)) => {
            return Err(Box::new(
                (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    Json(json!({ "error": "body too large" })),
                )
                    .into_response(),
            ));
        }
    };
    if body.len() > BODY_LIMIT {
        return Err(Box::new(
            (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({ "error": "body too large" })),
            )
                .into_response(),
        ));
    }
    if body.is_empty() {
        return Ok(Value::Object(Default::default()));
    }
    match omb_backend::json_input::from_slice::<Value>(&body) {
        Ok(object @ Value::Object(_)) => Ok(object),
        Ok(_) => Ok(Value::Object(Default::default())),
        Err(_) => Err(Box::new(
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "invalid JSON body" })),
            )
                .into_response(),
        )),
    }
}

fn body_string(body: &Value, key: &str) -> String {
    body.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn valid_attempt_id(value: &str) -> Option<String> {
    if (8..=64).contains(&value.len()) && is_word(value) {
        Some(value.to_owned())
    } else {
        None
    }
}

fn parse_pairing_create(
    body: &Value,
    session_max_ms: u64,
) -> Result<PairingRequest, Box<Response>> {
    let within = |key: &str, min: u64, max: u64| -> Result<Option<u64>, Box<Response>> {
        match body.get(key) {
            None => Ok(None),
            Some(Value::Number(number)) => match number.as_u64() {
                Some(value) if value >= min && value <= max => Ok(Some(value)),
                _ => Err(Box::new(
                    (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": "out of range" })),
                    )
                        .into_response(),
                )),
            },
            Some(_) => Err(Box::new(
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "out of range" })),
                )
                    .into_response(),
            )),
        }
    };
    let ttl_ms = within("ttlMs", 60_000, PAIRING_CODE_MAX_TTL_MS).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "ttlMs must be a whole number of milliseconds, from one minute to 24 hours",
            })),
        )
            .into_response()
    })?;
    let token_ttl_ms = within("tokenTtlMs", 60_000, session_max_ms).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!(
                    "a token lasts from one minute to {} days on this server (OMB_SESSION_MAX_DAYS)",
                    session_max_ms / 86_400_000
                ),
            })),
        )
            .into_response()
    })?;
    let scopes = match body.get("scopes") {
        Some(Value::Array(scopes)) => Some(
            scopes
                .iter()
                .filter_map(|scope| match scope.as_str() {
                    Some("admin") => Some(Scope::Admin),
                    Some("client") => Some(Scope::Client),
                    _ => None,
                })
                .collect(),
        ),
        _ => None,
    };
    let installation = match body.get("installation") {
        None => None,
        Some(Value::String(installation)) if is_installation(installation) => {
            Some(installation.clone())
        }
        Some(_) => {
            return Err(Box::new((
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": "installation must be a MausBot installation ID: mbx_ and 22 base64url characters",
                })),
            )
                .into_response()));
        }
    };
    let renewal = match body.get("renewal") {
        None => false,
        Some(Value::Bool(true)) if installation.is_some() => true,
        Some(_) => {
            return Err(Box::new(
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": "renewal is true or absent, and only with an installation",
                    })),
                )
                    .into_response(),
            ));
        }
    };
    Ok(PairingRequest {
        label: body_string(body, "label"),
        scopes,
        ttl_ms,
        token_ttl_ms,
        installation,
        renewal,
    })
}

fn bare_host(host: &str) -> &str {
    let host = host.trim().trim_matches(|ch| ch == '[' || ch == ']');
    match host.rsplit_once(':') {
        Some((name, port))
            if !port.contains(':') && port.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            name
        }
        _ => host,
    }
}

fn is_loopback_name(name: &str) -> bool {
    let name = name.to_lowercase();
    if name == "localhost" || name == "localhost." || name == "::1" {
        return true;
    }
    let parts: Vec<&str> = name.split('.').collect();
    parts.len() == 4
        && parts[0] == "127"
        && parts[1..]
            .iter()
            .all(|part| part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn is_private_name(name: &str) -> bool {
    let name = name.to_lowercase();
    let parts: Vec<&str> = name.split('.').collect();
    if parts.len() == 4
        && parts
            .iter()
            .all(|part| part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        let numbers: Vec<u8> = parts
            .iter()
            .filter_map(|part| part.parse::<u8>().ok().filter(|_| part.len() <= 3))
            .collect();
        if numbers.len() == 4 {
            let (a, b) = (numbers[0], numbers[1]);
            return a == 127
                || a == 10
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && b == 168)
                || (a == 169 && b == 254)
                || (a == 100 && (64..=127).contains(&b));
        }
        return false;
    }
    if let Some(stripped) = name.strip_prefix("::ffff:") {
        return is_private_name(stripped);
    }
    if name.contains(':') {
        let lower = name.to_lowercase();
        return lower == "::1"
            || lower.starts_with("fc")
            || lower.starts_with("fd")
            || ["fe8", "fe9", "fea", "feb"]
                .iter()
                .any(|prefix| lower.starts_with(prefix));
    }
    if is_loopback_name(&name)
        || [".ts.net", ".local", ".home.arpa"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
    {
        return true;
    }
    !name.contains('.')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn pairing_link_base(headers: &HeaderMap) -> Option<String> {
    if let Some(configured) = std::env::var("OMB_PUBLIC_URL")
        .ok()
        .map(|url| url.trim().trim_end_matches('/').to_owned())
        .filter(|url| !url.is_empty())
    {
        return Some(configured);
    }
    let origin = request_origin(headers)?;
    let (proto, host) = origin.split_once("://")?;
    let name = bare_host(host);
    if is_loopback_name(host) || is_loopback_name(name) {
        return None;
    }
    if proto == "https" || (proto == "http" && is_private_name(name)) {
        Some(origin)
    } else {
        None
    }
}

fn encode_uri_component(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            )
        {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn phone_pairing_link(address: &str, token: &str, name: &str) -> Option<String> {
    if address.is_empty()
        || !token.starts_with(CREDENTIAL_PREFIX)
        || token.len() != CREDENTIAL_PREFIX.len() + 43
    {
        return None;
    }
    let mut fields = vec![
        format!("address={}", encode_uri_component(address)),
        format!("token={}", encode_uri_component(token)),
    ];
    if !name.trim().is_empty() {
        fields.push(format!("name={}", encode_uri_component(name.trim())));
    }
    Some(format!("openmausbot://pair?{}", fields.join("&")))
}

fn serialize_cookie(name: &str, token: &str, max_age: u64, secure: bool) -> String {
    if secure {
        format!("{name}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}; Secure")
    } else {
        format!("{name}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}")
    }
}

fn clear_cookie(name: &str) -> String {
    format!("{name}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0")
}

fn exchange_refusal(
    status: StatusCode,
    code: &str,
    error: String,
    error_key: Option<&str>,
) -> Response {
    let mut body = json!({ "error": error, "code": code });
    if let Some(key) = error_key {
        body["errorKey"] = Value::String(key.to_owned());
    }
    (status, Json(body)).into_response()
}

fn exchange_failure(refusal: ExchangeRefusal, source: &str, detail: &str) -> Response {
    if !matches!(refusal, ExchangeRefusal::Storage) {
        eprintln!("pairing refused from {source}: {detail}");
    }
    match refusal {
        ExchangeRefusal::BadInput {
            status,
            code,
            error,
            error_key,
        } => exchange_refusal(status, code, error, error_key),
        ExchangeRefusal::WrongCode => exchange_refusal(
            StatusCode::UNAUTHORIZED,
            "pairing_code_wrong",
            "pairing code is wrong or has expired; create a new one on the server".to_owned(),
            Some("serverError.pair.codeWrong"),
        ),
        ExchangeRefusal::Storage => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "the pairing could not be completed" })),
        )
            .into_response(),
        ExchangeRefusal::Locked { retry_after_ms } => {
            let now = system_now_ms();
            let until = now + retry_after_ms;
            let seconds = retry_after_ms.div_ceil(1000);
            let time = utc_clock(until);
            (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({
                    "error": format!("Too many wrong codes. Try again at {time}."),
                    "errorKey": "serverError.pair.tooMany",
                    "errorParams": { "seconds": seconds, "until": until, "time": time },
                    "code": "pairing_too_many",
                })),
            )
                .into_response()
        }
    }
}

fn valid_id(path: &str, prefix: &str) -> Option<String> {
    let id = path.strip_prefix(prefix)?;
    if !id.is_empty() && is_word(id) {
        Some(id.to_owned())
    } else {
        None
    }
}

fn standalone(
    state: &AppState,
    headers: &HeaderMap,
    method: &Method,
    needs_admin: bool,
) -> Result<(Arc<StandaloneAuth>, Caller), Box<Response>> {
    let Some(auth) = state.standalone.as_ref() else {
        return Err(Box::new(StatusCode::NOT_FOUND.into_response()));
    };
    if !needs_admin {
        return Ok((
            Arc::clone(auth),
            authenticate_caller(auth, headers, method)?,
        ));
    }
    let caller = authenticate_caller(auth, headers, method)?;
    if !caller.admin() {
        return Err(Box::new(scope_refusal()));
    }
    if let Caller::Session { cookie_only, .. } = &caller
        && *cookie_only
        && *method != Method::GET
        && !proves_same_origin(headers)
    {
        return Err(Box::new((
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "forbidden: this browser's session makes changes only from its own page",
                "errorKey": "serverError.auth.browserSessionOwnPage",
            })),
        )
            .into_response()));
    }
    Ok((Arc::clone(auth), caller))
}

pub(super) async fn logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let Some(auth) = state.standalone.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match auth.write_session(&headers) {
        Ok(Some(grant)) => {
            let mut store = auth.lock();
            if !store.sessions.iter().any(|record| {
                record.id == grant.id
                    && record.expires_at > (store.now)()
                    && grant.authority.matches(record)
            }) {
                return session_end_body("session_revoked");
            }
            if store.revoke_session(&grant.id, false).is_err() {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": "could not revoke that session" })),
                )
                    .into_response();
            }
        }
        Ok(None) => (),
        Err(response) => return *response,
    }
    (
        [(header::SET_COOKIE, clear_cookie(auth.desktop.cookie_name()))],
        Json(json!({ "ok": true })),
    )
        .into_response()
}

pub(super) async fn issue_stream_ticket(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let Some(auth) = state.standalone.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let grant = match auth.write_session(&headers) {
        Ok(Some(grant)) => grant,
        Ok(None) => {
            return Json(json!({ "ticket": null, "reason": "loopback needs no ticket" }))
                .into_response();
        }
        Err(response) => return *response,
    };
    let Ok(bytes) = random_bytes::<24>() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let ticket = format!(
        "omb_tick_{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    );
    let mut store = auth.lock();
    let now = (store.now)();
    store.tickets.retain(|entry| entry.expires_at > now);
    let mine: Vec<_> = store
        .tickets
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| (entry.grant.id == grant.id).then_some(index))
        .collect();
    if mine.len() >= STREAM_TICKETS_PER_SESSION {
        store.tickets.remove(mine[0]);
    }
    let expires_at = now.saturating_add(STREAM_TICKET_TTL_MS);
    store.tickets.push_back(StreamTicket {
        digest: sha_hex(&ticket),
        expires_at,
        grant,
    });
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "ticket": ticket, "expiresAt": expires_at })),
    )
        .into_response()
}

pub(super) async fn pairing_collection(
    State(state): State<Arc<AppState>>,
    request: Request,
) -> Response {
    match *request.method() {
        Method::POST => create_pairing(State(state), request).await,
        Method::GET => list_pairings(State(state), request).await,
        _ => {
            let path = request.uri().path().to_owned();
            let method = request.method().clone();
            no_route(&method, &path)
        }
    }
}

async fn create_pairing(State(state): State<Arc<AppState>>, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    if request.method() != Method::POST {
        return no_route(request.method(), &path);
    }
    let headers = request.headers().clone();
    let (auth, caller) = match standalone(&state, &headers, request.method(), true) {
        Ok(ready) => ready,
        Err(response) => return *response,
    };
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    if let Caller::Session { ref id, .. } = caller
        && !auth.lock().is_live(id)
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "error": "Your session ended. Sign in again before creating a pairing code.",
            })),
        )
            .into_response();
    }
    let max = auth.lock().session_max_ms;
    let input = match parse_pairing_create(&body, max) {
        Ok(input) => input,
        Err(response) => return *response,
    };
    let opened = match auth.lock().open_pairing(input) {
        Ok(opened) => opened,
        Err(OpenRefusal::InstallationRemoved) => {
            return exchange_refusal(
                StatusCode::FORBIDDEN,
                "installation_removed",
                "unauthorized: this copy of MausBot was removed from this place; connect it again from the app".into(),
                Some("serverError.auth.installationRemoved"),
            );
        }
        Err(OpenRefusal::Storage) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "the pairing code could not be created" })),
            )
                .into_response();
        }
    };
    let code = format_pairing_code(&opened.code);
    let base = pairing_link_base(&headers);
    let server_name = auth.server_name();
    let invite = base
        .as_deref()
        .and_then(|base| phone_pairing_link(base, &opened.credential, &server_name));
    Json(json!({
        "id": opened.id,
        "code": code,
        "credential": opened.credential,
        "expiresAt": opened.expires_at,
        "url": base.as_deref().map(|base| format!("{base}/pair#code={code}")),
        "inviteUrl": invite,
        "serverName": server_name,
        "phoneSecrets": false,
        "hint": if base.is_none() {
            Some("this server has no public address to put in a link: set OMB_PUBLIC_URL, or open /pair on the address you use and type the code")
        } else {
            None
        },
    }))
    .into_response()
}

async fn list_pairings(State(state): State<Arc<AppState>>, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    if request.method() != Method::GET {
        return no_route(request.method(), &path);
    }
    let (auth, _) = match standalone(&state, request.headers(), request.method(), true) {
        Ok(ready) => ready,
        Err(response) => return *response,
    };
    let pairings = auth.lock().open_pairings();
    Json(json!({
        "pairings": pairings,
        "publicUrl": pairing_link_base(request.headers()),
    }))
    .into_response()
}

pub(super) async fn cancel_pairing(
    State(state): State<Arc<AppState>>,
    request: Request,
) -> Response {
    let path = request.uri().path().to_owned();
    if request.method() != Method::DELETE {
        return no_route(request.method(), &path);
    }
    let (auth, _) = match standalone(&state, request.headers(), request.method(), true) {
        Ok(ready) => ready,
        Err(response) => return *response,
    };
    let Some(id) = valid_id(&path, "/api/auth/pairing/") else {
        return no_route(request.method(), &path);
    };
    if auth.lock().cancel_pairing(&id) {
        Json(json!({ "ok": true })).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "no such pairing code" })),
        )
            .into_response()
    }
}

pub(super) async fn exchange_pair(
    State(state): State<Arc<AppState>>,
    request: Request,
) -> Response {
    let path = request.uri().path().to_owned();
    if request.method() != Method::POST {
        return no_route(request.method(), &path);
    }
    if !is_json_content(request.headers()) {
        return exchange_refusal(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "pairing_bad_request",
            "send the pairing code as JSON (content-type: application/json)".to_owned(),
            None,
        );
    }
    let Some(auth) = state.standalone.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let source = request_source(&request);
    let headers = request.headers().clone();
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let installation = body
        .get("installation")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let attempt_id = body
        .get("attemptId")
        .and_then(Value::as_str)
        .and_then(valid_attempt_id);
    let browser = body.get("browser").and_then(Value::as_bool) == Some(true);
    let wants_cookie = body.get("cookie").and_then(Value::as_bool) == Some(true);
    if browser && body.get("preview").and_then(Value::as_bool) == Some(true) {
        let credential = body_string(&body, "code");
        return match auth.lock().preview(&credential) {
            Some(expires_at) => {
                Json(json!({ "owner": null, "expiresAt": expires_at })).into_response()
            }
            None => exchange_refusal(
                StatusCode::UNAUTHORIZED,
                "pairing_link_expired",
                "this sign-in link has expired or was already used".to_owned(),
                Some("serverError.pair.linkExpired"),
            ),
        };
    }
    if browser && !wants_cookie {
        return exchange_refusal(
            StatusCode::BAD_REQUEST,
            "pairing_bad_request",
            "a browser sign-in sets this browser's cookie; send cookie: true".to_owned(),
            None,
        );
    }
    let input = ExchangeInput {
        code: body_string(&body, "code"),
        label: body_string(&body, "label"),
        source: source.clone(),
        user_agent: header_text(&headers, header::USER_AGENT).map(str::to_owned),
        platform: None,
        installation,
        attempt_id,
        browser,
    };
    let previous_cookie = if wants_cookie && proves_same_origin(&headers) {
        cookie_value(&headers, auth.desktop.cookie_name())
    } else {
        None
    };
    let result = match auth.lock().exchange_with_cookie(input, previous_cookie) {
        Ok(result) => result,
        Err(refusal) => return exchange_failure(refusal, &source, "exchange refused"),
    };
    let environment = auth.environment();
    if wants_cookie {
        let secure = request_origin(&headers).is_some_and(|origin| origin.starts_with("https://"));
        let max_age = result.session.expires_at.saturating_sub(system_now_ms()) / 1000;
        let mut response = Json(json!({
            "session": result.session,
            "environment": environment,
        }))
        .into_response();
        response.headers_mut().insert(
            header::SET_COOKIE,
            HeaderValue::from_str(&serialize_cookie(
                auth.desktop.cookie_name(),
                &result.token,
                max_age.max(1),
                secure,
            ))
            .expect("cookie is header-safe"),
        );
        response
    } else {
        Json(json!({
            "token": result.token,
            "session": result.session,
            "environment": environment,
        }))
        .into_response()
    }
}

pub(super) async fn exchange_legacy(
    State(state): State<Arc<AppState>>,
    request: Request,
) -> Response {
    let path = request.uri().path().to_owned();
    if request.method() != Method::POST {
        return no_route(request.method(), &path);
    }
    if !is_json_content(request.headers()) {
        return exchange_refusal(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "pairing_bad_request",
            "send the pairing credential as JSON (content-type: application/json)".to_owned(),
            None,
        );
    }
    let Some(auth) = state.standalone.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let source = request_source(&request);
    let headers = request.headers().clone();
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let credential = {
        let credential = body_string(&body, "credential");
        if credential.is_empty() {
            body_string(&body, "code")
        } else {
            credential
        }
    };
    let input = ExchangeInput {
        code: credential,
        label: body_string(&body, "deviceName"),
        source,
        user_agent: header_text(&headers, header::USER_AGENT).map(str::to_owned),
        platform: body
            .get("platform")
            .and_then(Value::as_str)
            .filter(|platform| {
                matches!(*platform, "ios" | "android" | "darwin" | "win32" | "linux")
            })
            .map(str::to_owned),
        installation: None,
        attempt_id: body
            .get("pairRequestId")
            .and_then(Value::as_str)
            .and_then(valid_attempt_id),
        browser: false,
    };
    let source = input.source.clone();
    match auth.lock().exchange(input) {
        Ok(result) => Json(json!({
            "token": result.token,
            "device": {
                "id": result.session.id,
                "name": result.session.label,
                "createdAt": result.session.created_at,
                "lastSeenAt": result.session.last_seen_at,
            },
            "serverName": auth.server_name(),
        }))
        .into_response(),
        Err(refusal) => exchange_failure(refusal, &source, "exchange refused"),
    }
}

pub(super) fn session_identity(auth: &StandaloneAuth, headers: &HeaderMap) -> Option<Response> {
    let token = bearer_token(headers)
        .filter(|token| token.starts_with(SESSION_PREFIX))
        .or_else(|| {
            let token = cookie_value(headers, auth.desktop.cookie_name())?;
            (!token.is_empty()).then_some(token)
        })?;
    let via = if bearer_token(headers).is_some_and(|token| token.starts_with(SESSION_PREFIX)) {
        "bearer"
    } else {
        if !same_origin(headers) {
            return Some(
                (
                    StatusCode::FORBIDDEN,
                    Json(json!({
                        "error": "forbidden: cross-origin request",
                        "errorKey": "serverError.auth.crossOrigin",
                    })),
                )
                    .into_response(),
            );
        }
        "cookie"
    };
    let mut store = auth.lock();
    match store.authenticate(token) {
        Some(session) if via == "bearer" && session.cookie_only => Some(
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "error": "unauthorized: this session belongs to a browser; sign in with a pairing code",
                    "errorKey": "serverError.auth.browserSessionBearer",
                })),
            )
                .into_response(),
        ),
        Some(session) => {
            let record = store.sessions.iter().find(|record| record.id == session.id)?;
            let owner = session.scopes.contains(&Scope::Admin)
                || record.extra.get("audience").and_then(Value::as_str) == Some("own");
            let key = person_key(&session.id, record.extra.get("email").and_then(Value::as_str));
            let mut body = json!({
                "kind": "session",
                "id": session.id,
                "label": session.label,
                "scopes": session.scopes,
                "expiresAt": session.expires_at,
                "via": via,
                "environmentId": auth.environment_id(),
            });
            if !owner { body["reactor"] = json!(key); }
            if !owner || store.has_other_people() { body["speaker"] = json!(key); }
            Some(Json(body).into_response())
        },
        None => Some(session_end_body(store.session_end(token))),
    }
}

pub(super) async fn list_sessions(
    State(state): State<Arc<AppState>>,
    request: Request,
) -> Response {
    let path = request.uri().path().to_owned();
    if request.method() != Method::GET {
        return no_route(request.method(), &path);
    }
    let (auth, caller) = match standalone(&state, request.headers(), request.method(), true) {
        Ok(ready) => ready,
        Err(response) => return *response,
    };
    let sessions = auth.lock().list();
    let current = match caller {
        Caller::Session { id, .. } => Value::String(id),
        Caller::Loopback => Value::Null,
    };
    Json(json!({ "sessions": sessions, "current": current })).into_response()
}

pub(super) async fn revoke_session(
    State(state): State<Arc<AppState>>,
    request: Request,
) -> Response {
    let path = request.uri().path().to_owned();
    if request.method() != Method::DELETE {
        return no_route(request.method(), &path);
    }
    let (auth, caller) = match standalone(&state, request.headers(), request.method(), true) {
        Ok(ready) => ready,
        Err(response) => return *response,
    };
    let Some(id) = valid_id(&path, "/api/auth/sessions/") else {
        return no_route(request.method(), &path);
    };
    match auth.lock().remove_device(&id) {
        Ok(true) => (),
        Ok(false) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "no such session" })),
            )
                .into_response();
        }
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "could not revoke that session" })),
            )
                .into_response();
        }
    }
    let mut response = Json(json!({ "ok": true })).into_response();
    if let Caller::Session { id: own, via, .. } = caller
        && own == id
        && via == "cookie"
    {
        response.headers_mut().insert(
            header::SET_COOKIE,
            HeaderValue::from_str(&clear_cookie(auth.desktop.cookie_name()))
                .expect("cookie is header-safe"),
        );
    }
    response
}

#[derive(Clone)]
enum PairingInput {
    Code(String),
    Credential(String),
    Wrong(Problem),
    Empty,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Problem {
    Email,
    OldCode,
    ScriptKey,
    NotACode,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, SessionStore) {
        let dir = tempfile::tempdir().expect("fixture dir");
        let store = SessionStore::open(dir.path()).expect("open store");
        (dir, store)
    }

    fn open(store: &mut SessionStore, scopes: Vec<Scope>) -> OpenedPairing {
        store
            .open_pairing(PairingRequest {
                label: "Fixture phone".into(),
                scopes: Some(scopes),
                ttl_ms: None,
                token_ttl_ms: None,
                installation: None,
                renewal: false,
            })
            .expect("open pairing")
    }

    fn exchange_credential(
        store: &mut SessionStore,
        credential: &str,
        attempt: Option<&str>,
    ) -> Result<ExchangeResult, ExchangeRefusal> {
        store.exchange(ExchangeInput {
            code: credential.to_owned(),
            label: "Fixture phone".into(),
            source: "192.0.2.42".into(),
            user_agent: None,
            platform: Some("ios".into()),
            installation: None,
            attempt_id: attempt.map(str::to_owned),
            browser: false,
        })
    }

    #[test]
    fn pairing_again_rolls_back_until_the_session_store_is_published() {
        let (dir, mut store) = store();
        let opened = open(&mut store, vec![Scope::Client]);
        let previous = exchange_credential(&mut store, &opened.credential, None).unwrap();
        let invitation = open(&mut store, vec![Scope::Client]);
        let input = || ExchangeInput {
            code: invitation.credential.clone(),
            label: "Replacement browser".into(),
            source: "192.0.2.42".into(),
            user_agent: None,
            platform: None,
            installation: None,
            attempt_id: Some("replace-browser".into()),
            browser: false,
        };
        let path = dir.path().join("sessions.json");
        let saved = dir.path().join("sessions.saved");
        let revisions = store.revisions.subscribe();
        std::fs::rename(&path, &saved).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(matches!(
            store.exchange_with_cookie(input(), Some(&previous.token)),
            Err(ExchangeRefusal::Storage)
        ));
        assert_eq!(store.sessions.len(), 1);
        assert_eq!(store.sessions[0].id, previous.session.id);
        assert!(store.ended.is_empty());
        assert!(!revisions.has_changed().unwrap());

        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&saved, &path).unwrap();
        store.fail_directory_sync = true;
        assert!(matches!(
            store.exchange_with_cookie(input(), Some(&previous.token)),
            Err(ExchangeRefusal::Storage)
        ));
        assert!(revisions.has_changed().unwrap());
        assert_eq!(store.sessions.len(), 1);
        assert_eq!(store.session_end(&previous.token), "session_revoked");
        let published = std::fs::read(&path).unwrap();
        assert!(matches!(
            store.exchange_with_cookie(input(), Some(&previous.token)),
            Err(ExchangeRefusal::Storage)
        ));
        store.fail_directory_sync = false;
        let next = store
            .exchange_with_cookie(input(), Some(&previous.token))
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), published);
        let replay = store
            .exchange_with_cookie(input(), Some(&next.token))
            .unwrap();
        assert_eq!(replay.token, next.token);
        assert_eq!(store.sessions.len(), 1);
        let mut reopened = SessionStore::open(dir.path()).unwrap();
        assert!(reopened.authenticate(&previous.token).is_none());
        assert_eq!(reopened.session_end(&previous.token), "session_revoked");
        assert_eq!(
            reopened.authenticate(&next.token).unwrap().id,
            next.session.id
        );
        assert!(
            public_session(&reopened.sessions[0], true)
                .paired_again_at
                .is_some()
        );
        assert!(store.revoke_session(&next.session.id, false).unwrap());
        assert!(matches!(
            store.exchange(input()),
            Err(ExchangeRefusal::WrongCode)
        ));
    }

    fn read_auth(scopes: Vec<Scope>) -> (tempfile::TempDir, Arc<StandaloneAuth>, String) {
        let (dir, mut store) = store();
        let opened = open(&mut store, scopes);
        let session = exchange_credential(&mut store, &opened.credential, None).unwrap();
        let auth = Arc::new(StandaloneAuth {
            desktop: Arc::new(Desktop::for_fixture_test([b'a'; 43])),
            store: Mutex::new(store),
        });
        (dir, auth, session.token)
    }

    fn bearer_headers(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
        headers
    }

    #[tokio::test]
    async fn session_identity_keeps_person_keys_and_owner_labels_stable() {
        async fn identity(auth: &StandaloneAuth, token: &str) -> Value {
            let response = session_identity(auth, &bearer_headers(token)).unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap()
        }
        assert_eq!(person_key("session-1", None), "p_q4HO1hQmab4Qz5D83-3_6E");
        assert_eq!(
            person_key("ignored", Some(" Alice@Example.test ")),
            "p_mwSRMQvV2VxjtQIsxAp2nu"
        );
        let (_dir, auth, token) = read_auth(vec![Scope::Client]);
        let client = identity(&auth, &token).await;
        let key = person_key(client["id"].as_str().unwrap(), None);
        assert_eq!(client["reactor"], key);
        assert_eq!(client["speaker"], key);
        assert!(auth.has_other_people());
        auth.lock().sessions[0]
            .extra
            .insert("audience".into(), json!("own"));
        let own = identity(&auth, &token).await;
        assert!(own.get("reactor").is_none());
        assert!(own.get("speaker").is_none());
        assert!(!auth.has_other_people());
        let mut other = auth.lock().sessions[0].clone();
        other.id = "another-session".into();
        other.token_hash = sha_hex("another-token");
        other.extra.remove("audience");
        auth.lock().sessions.push(other);
        assert!(auth.has_other_people());
        let own = identity(&auth, &token).await;
        assert!(own.get("reactor").is_none());
        assert_eq!(own["speaker"], key);
        auth.lock().sessions[1].expires_at = 1;
        assert!(!auth.has_other_people());
        let own = identity(&auth, &token).await;
        assert!(own.get("speaker").is_none());
        let (_dir, admin, token) = read_auth(vec![Scope::Admin, Scope::Client]);
        let owner = identity(&admin, &token).await;
        assert!(owner.get("reactor").is_none());
        assert!(owner.get("speaker").is_none());
    }

    #[test]
    fn stream_tickets_expire_and_redeeming_does_not_renew_the_session() {
        let (dir, auth, token) = read_auth(vec![Scope::Client]);
        let grant = auth.read_session(&bearer_headers(&token)).unwrap().unwrap();
        let active = format!("omb_tick_{}", "a".repeat(32));
        let expired = format!("omb_tick_{}", "b".repeat(32));
        let session_expires = system_now_ms() + 60_000;
        {
            let mut store = auth.lock();
            store.sessions[0].expires_at = session_expires;
            for (ticket, expires_at) in [(&active, session_expires), (&expired, 1)] {
                store.tickets.push_back(StreamTicket {
                    digest: sha_hex(ticket),
                    expires_at,
                    grant: grant.clone(),
                });
            }
        }
        let path = dir.path().join("sessions.json");
        let bytes = std::fs::read(&path).unwrap();
        let headers = HeaderMap::new();
        assert_eq!(
            auth.read_stream_session(&headers, &expired)
                .err()
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let redeemed = auth.read_stream_session(&headers, &active).unwrap();
        assert_eq!(redeemed.live(), Some(session_expires));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(
            auth.read_stream_session(&headers, &active)
                .err()
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[test]
    fn refusing_admin_reads_preserves_client_expiry_and_registry_bytes() {
        let (dir, auth, token) = read_auth(vec![Scope::Client]);
        let expires = system_now_ms() + 60_000;
        {
            let mut store = auth.lock();
            store.sessions[0].expires_at = expires;
            store.sessions[0].last_seen_at = 0;
            store.persist().unwrap();
        }
        let path = dir.path().join("sessions.json");
        let bytes = std::fs::read(&path).unwrap();
        let mut cookie = HeaderMap::new();
        cookie.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{}={token}", auth.desktop.cookie_name())).unwrap(),
        );
        for headers in [bearer_headers(&token), cookie] {
            assert_eq!(
                auth.read_workspace_session(&headers, true)
                    .err()
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN
            );
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
        assert_eq!(auth.lock().sessions[0].expires_at, expires);
    }

    #[test]
    fn session_read_preserves_credential_precedence_and_browser_boundaries() {
        let (_dir, auth, token) = read_auth(vec![Scope::Client]);
        assert!(auth.read_session(&HeaderMap::new()).unwrap().is_none());
        let grant = auth.read_session(&bearer_headers(&token)).unwrap().unwrap();
        assert!(matches!(
            grant.viewer(),
            SessionViewer::Client { email: None }
        ));
        assert_eq!(grant.person(), None);
        let cookie = format!("{}={token}", auth.desktop.cookie_name());
        let mut headers = bearer_headers("omb_sess_invalid");
        headers.insert(header::COOKIE, HeaderValue::from_str(&cookie).unwrap());
        assert_eq!(
            auth.read_session(&headers).err().unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer omb_sess_invalid extra"),
        );
        assert_eq!(
            auth.read_session(&headers).err().unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        headers = bearer_headers(&token);
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{}=invalid", auth.desktop.cookie_name())).unwrap(),
        );
        assert_eq!(
            auth.read_session(&headers).unwrap().unwrap().id(),
            grant.id()
        );
        auth.lock().sessions[0].cookie_only = Some(true);
        assert_eq!(
            auth.read_session(&headers).err().unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        headers.remove(header::AUTHORIZATION);
        headers.insert(header::COOKIE, HeaderValue::from_str(&cookie).unwrap());
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:1234"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://other.example"),
        );
        assert_eq!(
            auth.read_session(&headers).err().unwrap().status(),
            StatusCode::FORBIDDEN
        );
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:1234"),
        );
        assert!(auth.read_session(&headers).unwrap().is_some());
    }

    #[test]
    fn session_read_live_is_nonrenewing_and_tracks_authority_and_expiry() {
        let (dir, auth, token) = read_auth(vec![Scope::Admin, Scope::Client]);
        auth.lock().sessions[0]
            .extra
            .insert("audience".into(), json!("guest"));
        let grant = auth.read_session(&bearer_headers(&token)).unwrap().unwrap();
        assert!(matches!(
            grant.viewer(),
            SessionViewer::Client { email: None }
        ));
        let path = dir.path().join("sessions.json");
        let bytes = std::fs::read(&path).unwrap();
        let changes = grant.changes();
        let expires = grant.live().unwrap();
        for _ in 0..100 {
            assert_eq!(grant.live(), Some(expires));
        }
        assert!(!changes.has_changed().unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        auth.lock().sessions[0].expires_at = 1;
        assert_eq!(grant.live(), None);
        auth.lock().sessions[0].expires_at = expires;
        auth.lock().sessions[0].extra.remove("audience");
        assert_eq!(grant.live(), None);
        let admin = auth.read_session(&bearer_headers(&token)).unwrap().unwrap();
        assert!(matches!(admin.viewer(), SessionViewer::Admin));
        auth.lock().sessions[0].scopes = vec![Scope::Client];
        assert_eq!(admin.live(), None);
        drop(auth);
        assert_eq!(grant.live(), None);
    }

    #[tokio::test]
    async fn session_read_notifies_committed_revocation_but_not_failed_publication() {
        let (dir, auth, token) = read_auth(vec![Scope::Client]);
        let grant = auth.read_session(&bearer_headers(&token)).unwrap().unwrap();
        let mut changes = grant.changes();
        let path = dir.path().join("sessions.json");
        let saved = dir.path().join("sessions.saved");
        std::fs::rename(&path, &saved).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(auth.lock().remove_device(grant.id()).is_err());
        assert!(!changes.has_changed().unwrap());
        assert!(grant.live().is_some());
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&saved, &path).unwrap();
        assert!(auth.lock().remove_device(grant.id()).unwrap());
        tokio::time::timeout(Duration::from_millis(100), changes.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(grant.live(), None);
    }

    #[test]
    fn other_http_reads_can_renew_a_live_grant_without_changing_its_viewer() {
        let (_dir, auth, token) = read_auth(vec![Scope::Client]);
        let grant = auth.read_session(&bearer_headers(&token)).unwrap().unwrap();
        let mut changes = grant.changes();
        let short = system_now_ms() + 60_000;
        auth.lock().sessions[0].expires_at = short;
        assert_eq!(grant.live(), Some(short));
        assert!(!changes.has_changed().unwrap());
        auth.read_session(&bearer_headers(&token)).unwrap().unwrap();
        assert!(grant.live().unwrap() > short);
        assert!(changes.has_changed().unwrap());
        changes.borrow_and_update();
        assert!(matches!(
            grant.viewer(),
            SessionViewer::Client { email: None }
        ));
        assert!(!changes.has_changed().unwrap());
    }

    #[test]
    fn invalid_and_revoked_bearers_finish_in_both_session_entry_points() {
        for identity in [false, true] {
            for revoked in [false, true] {
                let (_dir, mut store) = store();
                let token = if revoked {
                    let opened = open(&mut store, vec![Scope::Client]);
                    let result = exchange_credential(&mut store, &opened.credential, None).unwrap();
                    assert!(store.remove_device(&result.session.id).unwrap());
                    result.token
                } else {
                    "omb_sess_neverissued".to_owned()
                };
                let auth = StandaloneAuth {
                    desktop: Arc::new(Desktop::for_fixture_test([b'a'; 43])),
                    store: Mutex::new(store),
                };
                let (sent, received) = std::sync::mpsc::channel();
                let worker = std::thread::spawn(move || {
                    let mut headers = HeaderMap::new();
                    headers.insert(
                        header::AUTHORIZATION,
                        HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
                    );
                    let status = if identity {
                        session_identity(&auth, &headers).unwrap().status()
                    } else {
                        authenticate_caller(&auth, &headers, &Method::GET)
                            .err()
                            .unwrap()
                            .status()
                    };
                    sent.send(status).unwrap();
                });
                let status = received
                    .recv_timeout(Duration::from_secs(2))
                    .expect("denied session must not deadlock while reporting its end reason");
                assert_eq!(status, StatusCode::UNAUTHORIZED);
                worker.join().unwrap();
            }
        }
    }

    #[test]
    fn loopback_mutations_require_the_desktop_owner_proof() {
        let dir = tempfile::tempdir().unwrap();
        let owner = "a".repeat(43);
        let auth =
            StandaloneAuth::open(Arc::new(Desktop::for_fixture_test([b'a'; 43])), dir.path())
                .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:1234"));
        assert!(authenticate_caller(&auth, &headers, &Method::GET).is_ok());
        for method in [Method::POST, Method::DELETE] {
            assert_eq!(
                authenticate_caller(&auth, &headers, &method)
                    .err()
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN
            );
            headers.insert(
                "x-openmausbot-desktop-owner",
                HeaderValue::from_str(&owner).unwrap(),
            );
            assert!(authenticate_caller(&auth, &headers, &method).is_ok());
            headers.insert(
                "x-openmausbot-desktop-owner",
                HeaderValue::from_str(&"b".repeat(43)).unwrap(),
            );
            assert_eq!(
                authenticate_caller(&auth, &headers, &method)
                    .err()
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN
            );
            headers.remove("x-openmausbot-desktop-owner");
        }
    }

    async fn check_peer_address<L>(listener: L)
    where
        L: axum::serve::Listener<Addr = SocketAddr>,
        for<'a> PeerAddress:
            axum::extract::connect_info::Connected<axum::serve::IncomingStream<'a, L>>,
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let address = listener.local_addr().unwrap();
        let router = axum::Router::new().route(
            "/",
            axum::routing::get(|request: Request| async move { request_source(&request) }),
        );
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<PeerAddress>(),
            )
            .await
            .unwrap();
        });
        let mut socket = tokio::net::TcpStream::connect(address).await.unwrap();
        socket.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-For: 198.51.100.42\r\nConnection: close\r\n\r\n").await.unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).await.unwrap();
        server.abort();
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.ends_with("127.0.0.1"), "{response}");
    }

    #[tokio::test]
    async fn socket_peer_survives_the_plain_and_deadline_listeners() {
        check_peer_address(tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap()).await;
        #[cfg(feature = "companion-direct")]
        check_peer_address(omb_backend::write_deadline::DeadlineListener(
            tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap(),
        ))
        .await;
    }

    #[test]
    fn pairing_source_uses_the_verified_peer_and_ignores_forwarding_headers() {
        let peer: SocketAddr = "192.0.2.42:1234".parse().unwrap();
        let (_dir, mut store) = store();
        open(&mut store, vec![Scope::Client]);
        for attempt in 0..6 {
            let mut request = Request::builder()
                .header("x-forwarded-for", format!("198.51.100.{attempt}"))
                .header("forwarded", "for=203.0.113.42")
                .body(axum::body::Body::empty())
                .unwrap();
            assert_eq!(request_source(&request), "unknown");
            request
                .extensions_mut()
                .insert(ConnectInfo(PeerAddress(peer)));
            let source = request_source(&request);
            assert_eq!(source, "192.0.2.42");
            let result = store.exchange(ExchangeInput {
                code: "omb_pair_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
                label: String::new(),
                source,
                user_agent: None,
                platform: None,
                installation: None,
                attempt_id: None,
                browser: false,
            });
            if attempt == 5 {
                assert!(matches!(result, Err(ExchangeRefusal::Locked { .. })));
            } else {
                assert!(matches!(result, Err(ExchangeRefusal::WrongCode)));
            }
        }
    }

    #[test]
    fn unreadable_or_invalid_registry_is_preserved_and_refuses_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.json");
        for bytes in [
            "not JSON",
            "{",
            r#"{"version":2,"sessions":[]}"#,
            r#"{"version":1}"#,
            r#"{"version":1,"sessions":[{"id":"existing"}]}"#,
        ] {
            std::fs::write(&path, bytes).unwrap();
            assert!(matches!(
                SessionStore::open(dir.path()),
                Err(error) if error.kind() == io::ErrorKind::InvalidData
            ));
            assert_eq!(std::fs::read(&path).unwrap(), bytes.as_bytes());
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("sentinel"), "preserve").unwrap();
        assert!(SessionStore::open(dir.path()).is_err());
        assert_eq!(std::fs::read(path.join("sentinel")).unwrap(), b"preserve");
    }

    #[test]
    fn existing_session_fields_survive_and_keep_their_restrictions() {
        let (dir, mut store) = store();
        let opened = open(&mut store, vec![Scope::Admin, Scope::Client]);
        let result = exchange_credential(&mut store, &opened.credential, None).unwrap();
        drop(store);
        let path = dir.path().join("sessions.json");
        let mut file: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let now = system_now_ms();
        let expires = now + 60_000;
        file["sessions"][0]["expiresAt"] = json!(expires);
        file["sessions"][0]["fixedTerm"] = json!(true);
        file["sessions"][0]["audience"] = json!("guest");
        file["sessions"][0]["homeAddress"] = json!("192.0.2.42");
        file["sessions"][0]["pairedAgainAt"] = json!(now);
        std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        let mut reopened = SessionStore::open(dir.path()).unwrap();
        let authenticated = reopened.authenticate(&result.token).unwrap();
        assert_eq!(authenticated.scopes, vec![Scope::Client]);
        assert_eq!(authenticated.expires_at, expires);
        reopened.persist().unwrap();
        let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["sessions"][0], file["sessions"][0]);
    }

    #[test]
    fn future_session_timestamps_do_not_panic_or_discard_state() {
        let (dir, mut store) = store();
        let opened = open(&mut store, vec![Scope::Client]);
        let result = exchange_credential(&mut store, &opened.credential, None).unwrap();
        let now = system_now_ms();
        store.sessions[0].last_seen_at = now + 60_000;
        store
            .ended
            .push_back(("a".repeat(64), SessionEnd::Revoked, now + 60_000));
        store.persist().unwrap();
        drop(store);
        let mut reopened = SessionStore::open(dir.path()).unwrap();
        assert!(reopened.authenticate(&result.token).is_some());
        reopened.prune();
        assert_eq!(reopened.ended.len(), 1);
    }

    #[test]
    fn account_and_scoped_sessions_are_preserved_without_local_authority() {
        let (dir, mut store) = store();
        let opened = open(&mut store, vec![Scope::Admin]);
        let result = exchange_credential(&mut store, &opened.credential, None).unwrap();
        drop(store);
        let path = dir.path().join("sessions.json");
        let original: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for (field, value) in [
            ("email", json!("member@example.test")),
            ("userId", json!("member-id")),
            ("membershipAuthority", json!("portal")),
            ("teamRole", json!("admin")),
            ("moveIn", json!("one-bot")),
            ("owner", json!("workspace-owner")),
        ] {
            let mut file = original.clone();
            file["sessions"][0][field] = value;
            std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
            let mut reopened = SessionStore::open(dir.path()).unwrap();
            assert!(reopened.authenticate(&result.token).is_none(), "{field}");
            reopened.persist().unwrap();
            let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(saved["sessions"][0], file["sessions"][0]);
        }
    }

    #[test]
    fn pairing_code_redeems_once_then_reports_wrong() {
        let (_dir, mut store) = store();
        let opened = open(&mut store, vec![Scope::Client]);
        assert_eq!(normalize_pairing_code(&opened.code).len(), 12);

        let first = exchange_credential(&mut store, &opened.credential, Some("attempt-01"))
            .expect("first redeem");
        assert!(first.token.starts_with(SESSION_PREFIX));
        assert_eq!(first.session.scopes, vec![Scope::Client]);
        assert_eq!(first.session.device_kind, Some(DeviceKind::Phone));

        let retry = exchange_credential(&mut store, &opened.credential, Some("attempt-01"))
            .expect("same attempt replays");
        assert_eq!(retry.token, first.token);

        let reuse = exchange_credential(&mut store, &opened.credential, Some("attempt-02"));
        assert!(
            matches!(reuse, Err(ExchangeRefusal::WrongCode)),
            "a consumed code with a new attempt id is a wrong code"
        );
    }

    #[test]
    fn typed_code_redeems_regardless_of_dashes_and_case() {
        let (_dir, mut store) = store();
        let opened = open(&mut store, vec![Scope::Client]);
        let typed = opened.code.to_lowercase().replace('-', " ");
        let result = store
            .exchange(ExchangeInput {
                code: typed,
                label: "".into(),
                source: "192.0.2.42".into(),
                user_agent: None,
                platform: None,
                installation: None,
                attempt_id: None,
                browser: false,
            })
            .expect("typed redeem");
        assert_eq!(result.session.label, "Fixture phone");
    }

    #[test]
    fn wrong_input_kinds_report_their_own_code() {
        let (_dir, mut store) = store();
        let email = store.exchange(ExchangeInput {
            code: "12345678".into(),
            label: String::new(),
            source: "192.0.2.42".into(),
            user_agent: None,
            platform: None,
            installation: None,
            attempt_id: None,
            browser: false,
        });
        assert!(matches!(
            email,
            Err(ExchangeRefusal::BadInput {
                code: "pairing_email_code",
                ..
            })
        ));
        let old = store.exchange(ExchangeInput {
            code: "123456".into(),
            label: String::new(),
            source: "192.0.2.42".into(),
            user_agent: None,
            platform: None,
            installation: None,
            attempt_id: None,
            browser: false,
        });
        assert!(matches!(
            old,
            Err(ExchangeRefusal::BadInput {
                code: "pairing_old_code",
                ..
            })
        ));
        let script = store.exchange(ExchangeInput {
            code: "omb_sess_deadbeef".into(),
            label: String::new(),
            source: "192.0.2.42".into(),
            user_agent: None,
            platform: None,
            installation: None,
            attempt_id: None,
            browser: false,
        });
        assert!(matches!(
            script,
            Err(ExchangeRefusal::BadInput {
                code: "pairing_script_key",
                ..
            })
        ));
    }

    #[test]
    fn repeated_wrong_codes_lock_a_named_source() {
        let (_dir, mut store) = store();
        open(&mut store, vec![Scope::Client]);
        for _ in 0..5 {
            let wrong = exchange_credential(
                &mut store,
                "omb_pair_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                None,
            );
            assert!(matches!(wrong, Err(ExchangeRefusal::WrongCode)));
        }
        match exchange_credential(
            &mut store,
            "omb_pair_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            None,
        ) {
            Err(ExchangeRefusal::Locked { retry_after_ms }) => {
                assert!(retry_after_ms > 0 && retry_after_ms <= LOCKOUT_MS);
            }
            other => panic!("expected a lockout, got {}", other.is_ok()),
        }
    }

    #[test]
    fn unnamed_sources_burn_open_codes_instead_of_locking() {
        let (_dir, mut store) = store();
        open(&mut store, vec![Scope::Client]);
        let mut unnamed = ExchangeInput {
            code: "omb_pair_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
            label: String::new(),
            source: "unknown".into(),
            user_agent: None,
            platform: None,
            installation: None,
            attempt_id: None,
            browser: false,
        };
        for _ in 0..5 {
            unnamed.code = "omb_pair_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into();
            assert!(matches!(
                store.exchange(unnamed.clone()),
                Err(ExchangeRefusal::WrongCode)
            ));
        }
        assert!(
            store.open_pairings().is_empty(),
            "the unnamed lockout burns open codes instead of locking the loopback address"
        );
        let fresh = open(&mut store, vec![Scope::Client]);
        assert!(exchange_credential(&mut store, &fresh.credential, None).is_ok());
    }

    #[test]
    fn sessions_persist_without_secrets_and_reopen() {
        let (dir, mut store) = store();
        let opened = open(&mut store, vec![Scope::Client]);
        let result = exchange_credential(&mut store, &opened.credential, None).expect("redeem");
        drop(store);

        let persisted = std::fs::read_to_string(dir.path().join("sessions.json")).expect("read");
        assert!(!persisted.contains(&result.token));
        assert!(!persisted.contains(&opened.credential));
        let file: Value = serde_json::from_slice(persisted.as_bytes()).expect("json");
        assert_eq!(file["version"], 1);
        assert_eq!(file["sessions"].as_array().expect("sessions").len(), 1);
        assert_eq!(file["sessions"][0]["tokenHash"], sha_hex(&result.token));
        assert_eq!(file["sessions"][0]["scopes"], json!(["client"]));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join("sessions.json"))
                .expect("stat")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let mut reopened = SessionStore::open(dir.path()).expect("reopen");
        let session = reopened
            .authenticate(&result.token)
            .expect("live after reopen");
        assert_eq!(session.scopes, vec![Scope::Client]);
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_pairing_body_has_a_deadline() {
        let stream = futures_util::stream::pending::<Result<axum::body::Bytes, io::Error>>();
        let request = Request::new(axum::body::Body::from_stream(stream));
        let read = tokio::spawn(read_json_body(request));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(14)).await;
        assert!(!read.is_finished());
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(
            read.await.unwrap().unwrap_err().status(),
            StatusCode::REQUEST_TIMEOUT
        );
    }

    #[test]
    fn revocation_write_failure_preserves_state_and_can_be_retried() {
        let (dir, mut store) = store();
        let installation = "mbx_AAAAAAAAAAAAAAAAAAAAAA";
        let request = || PairingRequest {
            label: "phone".into(),
            scopes: Some(vec![Scope::Client]),
            ttl_ms: None,
            token_ttl_ms: None,
            installation: Some(installation.into()),
            renewal: false,
        };
        let opened = store.open_pairing(request()).unwrap();
        let result = store
            .exchange(ExchangeInput {
                code: opened.credential,
                label: "phone".into(),
                source: "192.0.2.42".into(),
                user_agent: None,
                platform: None,
                installation: Some(installation.into()),
                attempt_id: None,
                browser: false,
            })
            .unwrap();
        store.open_pairing(request()).unwrap();
        let before = serde_json::to_value(&store.sessions).unwrap();
        let path = dir.path().join("sessions.json");
        let saved = dir.path().join("sessions.saved");
        let bytes = std::fs::read(&path).unwrap();
        std::fs::rename(&path, &saved).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(store.remove_device(&result.session.id).is_err());
        assert_eq!(serde_json::to_value(&store.sessions).unwrap(), before);
        assert_eq!(store.pairings.len(), 1);
        assert!(store.ended.is_empty());
        assert!(store.removals.is_empty());
        assert_eq!(std::fs::read(&saved).unwrap(), bytes);
        assert!(store.authenticate(&result.token).is_some());
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&saved, &path).unwrap();
        assert!(store.remove_device(&result.session.id).unwrap());
        assert!(store.pairings.is_empty());
        let mut reopened = SessionStore::open(dir.path()).unwrap();
        assert!(reopened.authenticate(&result.token).is_none());
        assert_eq!(reopened.session_end(&result.token), "installation_removed");
        assert_eq!(reopened.removals[0]["installation"], installation);
    }

    #[test]
    fn logout_preserves_other_sessions_and_open_codes_for_the_same_installation() {
        let (dir, mut store) = store();
        let installation = "mbx_AAAAAAAAAAAAAAAAAAAAAA";
        let request = || PairingRequest {
            label: "phone".into(),
            scopes: Some(vec![Scope::Client]),
            ttl_ms: None,
            token_ttl_ms: None,
            installation: Some(installation.into()),
            renewal: false,
        };
        let mut pair = || {
            let opened = store.open_pairing(request()).unwrap();
            store
                .exchange(ExchangeInput {
                    code: opened.credential,
                    label: "phone".into(),
                    source: "192.0.2.42".into(),
                    user_agent: None,
                    platform: None,
                    installation: Some(installation.into()),
                    attempt_id: None,
                    browser: false,
                })
                .unwrap()
        };
        let first = pair();
        let sibling = pair();
        store.open_pairing(request()).unwrap();
        assert!(store.revoke_session(&first.session.id, false).unwrap());
        assert_eq!(store.pairings.len(), 1);
        assert!(store.removals.is_empty());
        let mut reopened = SessionStore::open(dir.path()).unwrap();
        assert_eq!(reopened.session_end(&first.token), "session_revoked");
        assert!(reopened.authenticate(&first.token).is_none());
        assert!(reopened.authenticate(&sibling.token).is_some());
        assert!(reopened.removals.is_empty());
    }

    #[test]
    fn removing_one_persons_installation_preserves_the_other_person_and_codes() {
        let (_dir, mut store) = store();
        let installation = "mbx_AAAAAAAAAAAAAAAAAAAAAA";
        let request = || PairingRequest {
            label: "phone".into(),
            scopes: Some(vec![Scope::Client]),
            ttl_ms: None,
            token_ttl_ms: None,
            installation: Some(installation.into()),
            renewal: false,
        };
        let mut sessions = Vec::new();
        for email in [" Alice@Example.test ", "bob@example.test"] {
            let opened = store.open_pairing(request()).unwrap();
            let result = store
                .exchange(ExchangeInput {
                    code: opened.credential,
                    label: "phone".into(),
                    source: "192.0.2.42".into(),
                    user_agent: None,
                    platform: None,
                    installation: Some(installation.into()),
                    attempt_id: None,
                    browser: false,
                })
                .unwrap();
            store
                .sessions
                .last_mut()
                .unwrap()
                .extra
                .insert("email".into(), json!(email));
            sessions.push(result);
            store.open_pairing(request()).unwrap();
            store.pairings.last_mut().unwrap().email = Some(email.to_owned());
        }
        store.persist().unwrap();
        assert!(store.remove_device(&sessions[0].session.id).unwrap());
        assert_eq!(store.sessions.len(), 1);
        assert_eq!(store.sessions[0].id, sessions[1].session.id);
        assert_eq!(store.pairings.len(), 1);
        assert_eq!(store.pairings[0].email.as_deref(), Some("bob@example.test"));
        assert_eq!(store.removals.len(), 1);
        assert_eq!(store.removals[0]["email"], "alice@example.test");
        assert_eq!(
            store.session_end(&sessions[0].token),
            "installation_removed"
        );
        assert!(
            !store
                .ended
                .iter()
                .any(|(hash, _, _)| hash == &sha_hex(&sessions[1].token))
        );
        store.open_pairing(request()).unwrap();
        assert_eq!(store.removals[0]["email"], "alice@example.test");
    }

    #[test]
    fn revoking_an_installation_ends_every_persons_copy_and_nothing_else() {
        let (_dir, mut store) = store();
        let mine = "mbx_AAAAAAAAAAAAAAAAAAAAAA";
        let other = "mbx_BBBBBBBBBBBBBBBBBBBBBB";
        let request = |installation: &str| PairingRequest {
            label: "extension".into(),
            scopes: Some(vec![Scope::Client]),
            ttl_ms: None,
            token_ttl_ms: None,
            installation: Some(installation.into()),
            renewal: false,
        };
        let mut tokens = Vec::new();
        for (installation, email) in [
            (mine, "alice@example.test"),
            (mine, "bob@example.test"),
            (other, "alice@example.test"),
        ] {
            let opened = store.open_pairing(request(installation)).unwrap();
            let result = store
                .exchange(ExchangeInput {
                    code: opened.credential,
                    label: "extension".into(),
                    source: "127.0.0.1".into(),
                    user_agent: None,
                    platform: None,
                    installation: Some(installation.into()),
                    attempt_id: None,
                    browser: false,
                })
                .unwrap();
            store
                .sessions
                .last_mut()
                .unwrap()
                .extra
                .insert("email".into(), json!(email));
            tokens.push(result.token);
        }
        store.open_pairing(request(mine)).unwrap();
        store.persist().unwrap();
        assert_eq!(store.revoke_installation(mine).unwrap(), 2);
        assert_eq!(store.sessions.len(), 1);
        assert_eq!(store.sessions[0].installation.as_deref(), Some(other));
        assert!(
            store
                .pairings
                .iter()
                .all(|pairing| pairing.installation.as_deref() != Some(mine))
        );
        assert_eq!(store.removals.len(), 1);
        assert_eq!(store.removals[0]["installation"], mine);
        assert!(store.removals[0].get("email").is_none());
        assert_eq!(store.session_end(&tokens[0]), "installation_removed");
        assert_eq!(store.session_end(&tokens[1]), "installation_removed");
        assert_ne!(store.session_end(&tokens[2]), "installation_removed");
        assert_eq!(store.revoke_installation(mine).unwrap(), 0);
    }

    #[test]
    fn upstream_tombstones_keep_their_reasons_timestamps_and_person_scope() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.json");
        let now = system_now_ms();
        let installation = "mbx_AAAAAAAAAAAAAAAAAAAAAA";
        let reasons = [
            "session_expired",
            "session_role_changed",
            "session_revoked",
            "installation_removed",
            "team_left",
        ];
        let file = json!({
            "version": 1, "sessions": [],
            "ended": reasons.iter().enumerate().map(|(index, reason)| json!({ "tokenHash": format!("{index:064x}"), "reason": reason, "at": now - 1000 })).collect::<Vec<_>>(),
            "removedInstallations": [
                { "installation": installation, "at": now - 500, "except": ["restored@example.test"] },
                { "installation": installation, "at": now - 100, "email": "member@example.test" },
            ],
        });
        std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        let mut store = SessionStore::open(dir.path()).unwrap();
        store.persist().unwrap();
        let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved, file);
        let request = |renewal| PairingRequest {
            label: "phone".into(),
            scopes: Some(vec![Scope::Client]),
            ttl_ms: None,
            token_ttl_ms: None,
            installation: Some(installation.into()),
            renewal,
        };
        assert!(matches!(
            store.open_pairing(request(true)),
            Err(OpenRefusal::InstallationRemoved)
        ));
        store.open_pairing(request(false)).unwrap();
        assert_eq!(
            store.removals,
            vec![file["removedInstallations"][1].clone()]
        );
        assert!(store.open_pairing(request(true)).is_ok());
    }

    #[test]
    fn revoked_sessions_stop_authenticating_and_report_revoked() {
        let (_dir, mut store) = store();
        let opened = open(&mut store, vec![Scope::Client]);
        let result = exchange_credential(&mut store, &opened.credential, None).expect("redeem");
        assert!(store.remove_device(&result.session.id).unwrap());
        assert!(!store.remove_device(&result.session.id).unwrap());
        assert!(store.authenticate(&result.token).is_none());
        assert_eq!(store.session_end(&result.token), "session_revoked");
        assert_eq!(store.session_end("omb_sess_neverissued"), "session_unknown");
    }

    #[test]
    fn expired_sessions_do_not_authenticate() {
        let (_dir, mut store) = store();
        let opened = open(&mut store, vec![Scope::Client]);
        let result = exchange_credential(&mut store, &opened.credential, None).expect("redeem");
        let past = system_now_ms().saturating_sub(1);
        store.sessions[0].expires_at = past;
        assert!(store.authenticate(&result.token).is_none());
        assert_eq!(store.session_end(&result.token), "session_expired");
        assert!(store.list().is_empty());
        assert_eq!(store.session_end(&result.token), "session_expired");
    }

    #[test]
    fn removing_an_installation_blocks_renewal_but_not_fresh_sign_in() {
        let (_dir, mut store) = store();
        let installation = "mbx_AAAAAAAAAAAAAAAAAAAAAA".to_owned();
        let opened = store
            .open_pairing(PairingRequest {
                label: String::new(),
                scopes: Some(vec![Scope::Client]),
                ttl_ms: None,
                token_ttl_ms: None,
                installation: Some(installation.clone()),
                renewal: false,
            })
            .expect("installation pairing");
        let result = store
            .exchange(ExchangeInput {
                code: opened.credential.clone(),
                label: "MausBot".into(),
                source: "192.0.2.42".into(),
                user_agent: None,
                platform: None,
                installation: Some(installation.clone()),
                attempt_id: None,
                browser: false,
            })
            .expect("installation redeem");
        assert_eq!(result.session.scopes, vec![Scope::Client]);
        assert!(store.remove_device(&result.session.id).unwrap());
        assert!(store.list().is_empty());

        let renewal = store.open_pairing(PairingRequest {
            label: String::new(),
            scopes: Some(vec![Scope::Client]),
            ttl_ms: None,
            token_ttl_ms: None,
            installation: Some(installation.clone()),
            renewal: true,
        });
        assert!(
            matches!(renewal, Err(OpenRefusal::InstallationRemoved)),
            "a renewal never lifts a removal"
        );
        let fresh = store
            .open_pairing(PairingRequest {
                label: String::new(),
                scopes: Some(vec![Scope::Client]),
                ttl_ms: None,
                token_ttl_ms: None,
                installation: Some(installation.clone()),
                renewal: false,
            })
            .expect("a fresh sign-in lifts the removal");
        assert!(exchange_credential(&mut store, &fresh.credential, None).is_err());
        let redeemed = store
            .exchange(ExchangeInput {
                code: fresh.credential.clone(),
                label: "MausBot".into(),
                source: "192.0.2.42".into(),
                user_agent: None,
                platform: None,
                installation: Some(installation),
                attempt_id: None,
                browser: false,
            })
            .expect("fresh installation redeem");
        assert_eq!(redeemed.session.scopes, vec![Scope::Client]);
    }

    #[test]
    fn installation_scoped_sessions_list_under_a_group_key() {
        let (_dir, mut store) = store();
        let installation = "mbx_BBBBBBBBBBBBBBBBBBBBBB".to_owned();
        let opened = store
            .open_pairing(PairingRequest {
                label: String::new(),
                scopes: Some(vec![Scope::Admin, Scope::Client]),
                ttl_ms: None,
                token_ttl_ms: None,
                installation: Some(installation),
                renewal: false,
            })
            .expect("installation pairing");
        let _ = store
            .exchange(ExchangeInput {
                code: opened.credential,
                label: "MausBot".into(),
                source: "192.0.2.42".into(),
                user_agent: None,
                platform: None,
                installation: Some("mbx_BBBBBBBBBBBBBBBBBBBBBB".into()),
                attempt_id: None,
                browser: false,
            })
            .expect("redeem");
        let listed = store.list();
        assert_eq!(listed.len(), 1);
        let group = listed[0].installation.as_deref().expect("group key");
        assert!(group.starts_with("mbg_"), "{group}");
        assert!(!group.contains("mbx_"));
    }
}

#[cfg(test)]
mod properties;
