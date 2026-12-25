use super::bot_api::{Attempt, Credentials, Outcome};
use super::folder;
use super::history::open_reader;
use super::own_home;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::Response;
use omb_backend::bot_api_door::{
    self as door, BAD_JSON, BODY_LIMIT, NO_LONGER_OWNER, NOT_JSON, OFF, Rate, TOO_LARGE,
};
use omb_backend::registry::{Part, read_leased_part};
use omb_backend::workspace_lease::WorkspaceLease;
use rustix::fs::{AtFlags, statat};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::fs::File;
use std::sync::{Arc, LazyLock, Mutex};
use tokio::sync::Mutex as Lease;

use super::webhooks::{answer, bearer};

static RATE: LazyLock<Mutex<Rate>> = LazyLock::new(Mutex::default);
static BASE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
static PENDING: LazyLock<Mutex<HashMap<String, Attempt>>> = LazyLock::new(Mutex::default);

const UNREADABLE: &str = "The Bot API could not be read";
const NO_THREAD: &str = "no such thread";
const NO_ATTACHMENT: &str = "no such reply attachment";
const MOVED_FILE: &str = "moved.json";

/// The minute's calls of a bot start again with a new key, a switch off or a switch on, as `BotApiManager` forgets them.
pub(super) fn forget_rate(bot: &str) {
    RATE.lock().expect("rate").clear(bot);
}

/// The rolling rows of refused calls that Node holds in memory until its next save: this backend saves them with the next
/// save too, and shows them to the settings view meanwhile.
pub(super) fn overlay(attempts: &mut Vec<Attempt>) {
    for row in PENDING.lock().expect("pending").values() {
        match attempts.iter().position(|kept| kept.id == row.id) {
            Some(at) => attempts[at] = row.clone(),
            None => attempts.push(row.clone()),
        }
    }
}

pub(super) fn flush(file: &mut Credentials, attempts: &mut Vec<Attempt>) {
    let rows: Vec<Attempt> = PENDING
        .lock()
        .expect("pending")
        .drain()
        .map(|(_, row)| row)
        .collect();
    for row in rows {
        file.put(attempts, row);
    }
}

fn error(status: u16, message: &str) -> Response {
    answer(
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        json!({ "error": message }),
    )
}

fn not_supported() -> Response {
    error(
        501,
        "This backend does not start a bot's turn from a Bot API call yet",
    )
}

fn frozen_words(root: &File) -> Option<String> {
    statat(root, MOVED_FILE, AtFlags::empty()).ok()?;
    let place = folder::read(root, MOVED_FILE, 64 * 1024)
        .ok()
        .and_then(|bytes| omb_backend::json_input::from_slice::<Value>(&bytes).ok())
        .and_then(|value| value.get("place")?.as_str().map(str::to_owned));
    Some(place.map_or_else(
        || "This bot lives on My Cloud now.".to_owned(),
        |place| format!("This bot lives on {place} now."),
    ))
}

pub(super) fn owner_available(root: &File) -> bool {
    std::env::var("OMB_DESKTOP_PARENT").as_deref() == Ok("1")
        && [
            "OMB_ADMIN_URL",
            "OMB_ADMIN_WORKSPACE",
            "OMB_ADMIN_MEMBERSHIP",
        ]
        .iter()
        .all(|name| std::env::var_os(name).is_none())
        && own_home::one_owner(root).unwrap_or(false)
}

struct State {
    readable: bool,
    file: Credentials,
    attempts: Vec<Attempt>,
    root: File,
    now: f64,
}

impl State {
    fn save(&mut self) {
        if !self.readable {
            return;
        }
        flush(&mut self.file, &mut self.attempts);
        if self.file.save(&self.root).is_err() {
            eprintln!("Could not save the Bot API settings");
        }
    }

    /// `record`: a row for a call the door turned away after the key was known.
    fn rejected(&mut self, bot: &str, status: u16, why: &str, preview: Option<&str>) {
        let preview = preview.filter(|text| !text.is_empty()).map(door::preview);
        let reason = (!why.is_empty()).then(|| door::reason(why));
        let (Some(preview), Some(reason)) = (
            preview.map_or(Some(None), |cut| cut.map(Some)),
            reason.map_or(Some(None), |cut| cut.map(Some)),
        ) else {
            return;
        };
        let row = Attempt::new(bot, self.now, status, reason, preview);
        self.file.put(&mut self.attempts, row);
        self.save();
    }

    /// `recordRefused`: one rolling row per burst of the same refusal.
    fn refused(&mut self, bot: &str, status: u16, why: &str) {
        if !self.readable {
            return;
        }
        let last = PENDING
            .lock()
            .expect("pending")
            .get(bot)
            .cloned()
            .or_else(|| {
                self.attempts
                    .iter()
                    .rev()
                    .find(|row| row.bot_id == bot)
                    .cloned()
            });
        if let Some(mut burst) = last.filter(|row| {
            matches!(row.outcome, Outcome::Rejected)
                && row.status_code == status
                && self.now - row.received_at <= door::REFUSED_BURST_MS
        }) {
            burst.received_at = self.now;
            burst.repeats = Some(burst.repeats.unwrap_or(1) + 1);
            PENDING
                .lock()
                .expect("pending")
                .insert(bot.to_owned(), burst);
            return;
        }
        let row = Attempt::new(bot, self.now, status, Some(why.to_owned()), None);
        self.file.put(&mut self.attempts, row);
        self.save();
    }
}

struct Checked {
    state: State,
    bot: Value,
    owner: bool,
}

fn now() -> f64 {
    crate::workspace::now_ms().map_or(0.0, |at| at as f64)
}

/// Everything the door settles before it reads a body: the freeze, a tenant's own endpoint, whether the API is on, the key
/// (in constant time) and whether the key may run unconfined.
fn check(
    lease: &WorkspaceLease,
    bot_id: &str,
    headers: &HeaderMap,
) -> Result<Checked, Box<Response>> {
    lease
        .ensure_current()
        .map_err(|_| Box::new(error(503, UNREADABLE)))?;
    let root = lease
        .open_root()
        .map_err(|_| Box::new(error(503, UNREADABLE)))?;
    if let Some(words) = frozen_words(&root) {
        return Err(Box::new(error(409, &words)));
    }
    let loaded = Credentials::load(&root);
    let readable = loaded.is_ok();
    let (file, attempts) = loaded.unwrap_or_else(|_| Credentials::empty());
    let roster =
        read_leased_part(lease, Part::Bots).map_err(|_| Box::new(error(503, UNREADABLE)))?;
    let bot = roster
        .as_array()
        .and_then(|bots| bots.iter().find(|bot| bot["id"] == bot_id))
        .cloned();
    let mut state = State {
        readable,
        file,
        attempts,
        root,
        now: now(),
    };
    let record = state
        .file
        .record(bot_id)
        .map(|row| (row.key_hash.clone(), row.marked_owner(), row.tenant()));
    if record
        .as_ref()
        .is_some_and(|(_, marked, tenant)| !marked && *tenant)
    {
        return Err(Box::new(error(403, "Use the tenant platform endpoint")));
    }
    let known = bot.is_some();
    let (Some((hash, marked, _)), Some(bot)) = (record, bot) else {
        if known {
            state.refused(bot_id, 403, OFF);
        }
        return Err(Box::new(error(403, OFF)));
    };
    if !door::key_matches(&hash, &bearer(headers)) {
        state.refused(bot_id, 401, "Invalid key");
        return Err(Box::new(error(401, "Invalid key")));
    }
    let owner = marked && owner_available(&state.root);
    Ok(Checked { state, bot, owner })
}

fn task_of<'a>(bot: &'a Value, thread: &str) -> Option<&'a Value> {
    bot["tasks"]
        .as_array()?
        .iter()
        .find(|task| task["threadId"] == thread)
}

fn lines_of(lease: &WorkspaceLease, thread: &str) -> Option<Vec<Value>> {
    let Some(db) = open_reader(lease.directory()).ok()? else {
        return Some(Vec::new());
    };
    let mut statement = db
        .prepare("SELECT json FROM messages WHERE thread_id = ? ORDER BY rowid")
        .ok()?;
    let rows = statement
        .query_map([thread], |row| row.get::<_, String>(0))
        .ok()?
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    rows.iter()
        .map(|text| omb_backend::json_input::from_str::<Value>(text).ok())
        .collect()
}

fn text_of<'a>(line: &'a Value, key: &str) -> Option<&'a str> {
    line.get(key)?.as_str()
}

fn pending_card(lines: &[Value]) -> bool {
    lines.iter().any(|line| {
        let card = &line["card"];
        card.get("requestId").is_some_and(|id| !id.is_null())
            && !omb_backend::routines::object::truthy(card.get("answered"))
            && !omb_backend::routines::object::truthy(card.get("dismissed"))
    })
}

/// `latestApiReply`: what answers the caller's own last message, up to the next thing anyone else typed.
fn latest_api_reply(lines: &[Value]) -> &[Value] {
    let Some(last) = lines
        .iter()
        .rposition(|line| line["role"] == "user" && line["via"] == "api")
    else {
        return &[];
    };
    let rest = &lines[last + 1..];
    let next = rest.iter().position(|line| line["role"] == "user");
    &rest[..next.unwrap_or(rest.len())]
}

fn reply_attachments(lines: &[Value]) -> Vec<Value> {
    lines
        .iter()
        .filter(|line| line["role"] == "bot")
        .flat_map(|line| {
            line["attachments"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .filter(|(_, attachment)| {
                    (attachment["kind"] == "image"
                        && !omb_backend::routines::object::truthy(attachment.get("fromTool")))
                        || attachment["kind"] == "file"
                })
                .map(|(index, attachment)| {
                    let mut grant = Map::new();
                    grant.insert("message".into(), line["id"].clone());
                    grant.insert("index".into(), index.into());
                    grant.insert("kind".into(), attachment["kind"].clone());
                    grant.insert("mime".into(), attachment["mime"].clone());
                    if let Some(name) = attachment["name"].as_str().filter(|name| !name.is_empty())
                    {
                        grant.insert("name".into(), name.into());
                    }
                    Value::Object(grant)
                })
                .collect::<Vec<_>>()
        })
        .take(8)
        .collect()
}

fn reply_text(lines: &[Value]) -> String {
    let joined = lines
        .iter()
        .filter(|line| line["role"] == "bot" && line["kind"] == "text")
        .filter_map(|line| text_of(line, "text"))
        .map(omb_backend::js_data::trim)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    omb_backend::template_privacy::redact_credentials(&joined, &[])
}

const DOWNLOAD_LIMIT: u64 = 500 * 1024 * 1024;

/// The attachment's file when it is a regular file straight inside the attachments folder, as `openMessageFile` would open it.
fn stored_file(
    lease: &WorkspaceLease,
    lines: &[Value],
    message: Option<&String>,
    index: Option<usize>,
) -> Option<(File, u64, String)> {
    let line = lines
        .iter()
        .find(|line| message.is_some_and(|id| line["id"] == id.as_str()))?;
    let attachment = line["attachments"].get(index?)?;
    let path = std::path::Path::new(attachment["path"].as_str()?);
    let folder = std::fs::canonicalize(lease.directory().join("attachments")).ok()?;
    if std::fs::canonicalize(path.parent()?).ok()? != folder
        || !std::fs::symlink_metadata(path).ok()?.is_file()
    {
        return None;
    }
    let file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    if length > DOWNLOAD_LIMIT {
        return None;
    }
    let typed = super::history::message_file::mime_of(path);
    let mime = attachment["mime"].as_str().unwrap_or_default();
    let content_type = if typed.starts_with(&format!("{mime};")) {
        typed.to_owned()
    } else {
        mime.to_owned()
    };
    Some((file, length, content_type))
}

fn file_response(file: File, length: u64, content_type: &str) -> Response {
    use tokio::io::AsyncReadExt;
    let body = Body::from_stream(futures_util::stream::try_unfold(
        tokio::fs::File::from_std(file),
        |mut file| async move {
            let mut chunk = vec![0; 64 * 1024];
            let read = file.read(&mut chunk).await?;
            chunk.truncate(read);
            Ok::<_, std::io::Error>((read > 0).then(|| (axum::body::Bytes::from(chunk), file)))
        },
    ));
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    if let Ok(value) = axum::http::HeaderValue::from_str(content_type) {
        headers.insert(axum::http::header::CONTENT_TYPE, value);
    }
    headers.insert(
        axum::http::header::CONTENT_LENGTH,
        axum::http::HeaderValue::from(length),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    headers.insert(
        "x-content-type-options",
        axum::http::HeaderValue::from_static("nosniff"),
    );
    response
}

fn read_thread(lease: &WorkspaceLease, checked: &Checked, uri: &Uri) -> Response {
    let query: Vec<(String, String)> =
        url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
            .into_owned()
            .collect();
    let named = |key: &str| query.iter().find(|(name, _)| name == key).map(|(_, v)| v);
    let thread = named("thread").map_or("", String::as_str);
    let task = door::is_id(thread)
        .then(|| task_of(&checked.bot, thread))
        .flatten()
        .filter(|task| {
            task["botApi"] == true
                && !omb_backend::routines::object::truthy(task.get("botApiPlatform"))
        });
    let Some(task) = task else {
        return error(404, NO_THREAD);
    };
    if task["botApiAsOwner"] == true && !checked.owner {
        return error(403, NO_LONGER_OWNER);
    }
    let Some(lines) = lines_of(lease, thread) else {
        return error(503, UNREADABLE);
    };
    let after = latest_api_reply(&lines);
    if named("message_id").is_some() || named("attachment_index").is_some() {
        let index = named("attachment_index")
            .filter(|raw| (1..=3).contains(&raw.len()) && raw.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|raw| raw.parse::<usize>().ok());
        let granted = reply_attachments(after).iter().any(|grant| {
            Some(&grant["message"]) == named("message_id").map(|id| json!(id)).as_ref()
                && index.is_some_and(|index| grant["index"] == index)
        });
        let stored = (granted && !pending_card(after))
            .then(|| stored_file(lease, after, named("message_id"), index))
            .flatten();
        return match stored {
            Some((file, length, content_type)) => file_response(file, length, &content_type),
            None => error(404, NO_ATTACHMENT),
        };
    }
    if pending_card(after) {
        return answer(
            StatusCode::ACCEPTED,
            json!({ "thread": thread, "status": "needs_approval" }),
        );
    }
    let attachments = reply_attachments(after);
    let mut body = Map::new();
    body.insert("reply".into(), reply_text(after).into());
    body.insert("thread".into(), thread.into());
    if !attachments.is_empty() {
        body.insert("attachments".into(), attachments.into());
    }
    answer(StatusCode::OK, Value::Object(body))
}

fn post(
    checked: Checked,
    bot_id: &str,
    headers: &HeaderMap,
    body: Result<Vec<u8>, u16>,
) -> Response {
    let Checked {
        mut state,
        bot,
        owner,
    } = checked;
    let state = &mut state;
    let early = |state: &mut State, status: u16, message: &str| {
        state.rejected(bot_id, status, message, None);
        error(status, message)
    };
    let raw = match body {
        Ok(raw) => raw,
        Err(413) => return early(state, 413, TOO_LARGE),
        Err(status) => return early(state, status, "Could not read webhook body"),
    };
    let json_type = headers
        .get_all("content-type")
        .iter()
        .next()
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_lowercase().contains("json"));
    if !json_type {
        return early(state, 415, NOT_JSON);
    }
    let text = String::from_utf8_lossy(&raw);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let Ok(parsed) = omb_backend::json_input::from_str::<Value>(text) else {
        return early(state, 400, BAD_JSON);
    };
    let call = match door::parse_call(&parsed) {
        Ok(call) => call,
        Err(issue) => return early(state, 400, &issue),
    };
    if !RATE.lock().expect("rate").admit(bot_id, state.now) {
        state.rejected(bot_id, 429, "Rate limit exceeded", Some(&call.message));
        return error(429, "Too many calls: this key takes 10 a minute");
    }
    let refuse = |state: &mut State, status: u16, message: &str| {
        state.rejected(bot_id, status, message, Some(&call.message));
        error(status, message)
    };
    if let Some(thread) = &call.thread {
        let task = task_of(&bot, thread).filter(|task| {
            task["botApi"] == true
                && !omb_backend::routines::object::truthy(task.get("botApiPlatform"))
        });
        let Some(task) = task else {
            return refuse(state, 404, NO_THREAD);
        };
        if task["botApiAsOwner"] == true && !owner {
            return refuse(state, 403, NO_LONGER_OWNER);
        }
    }
    if call
        .image
        .as_ref()
        .is_some_and(|image| !door::image_valid(image))
    {
        return refuse(state, 400, "Invalid image");
    }
    not_supported()
}

/// A tenant installation's endpoint: with no installation on the bot Node answers 401 before reading anything; one that
/// exists needs the platform journal, which this backend does not have.
async fn platform(lease: &Arc<Lease<WorkspaceLease>>, bot: &str, headers: &HeaderMap) -> Response {
    let held = lease.clone().lock_owned().await;
    let bot = bot.to_owned();
    let token = !bearer(headers).is_empty();
    tokio::task::spawn_blocking(move || {
        let Ok(root) = held.open_root() else {
            return error(503, UNREADABLE);
        };
        let Ok((file, _)) = Credentials::load(&root) else {
            return error(401, "unauthorized");
        };
        match file.record(&bot) {
            Some(row) if token && row.has_platform() && !row.marked_owner() => not_supported(),
            _ => error(401, "unauthorized"),
        }
    })
    .await
    .unwrap_or_else(|_| error(503, UNREADABLE))
}

pub(super) fn wanted(path: &str) -> bool {
    door::platform_bot_of_path(path).is_some() || door::bot_of_path(path).is_some()
}

/// Pinned Node's public Bot API door, on the webhook receiver; the caller has checked `wanted`.
pub(super) async fn serve(
    lease: &Arc<Lease<WorkspaceLease>>,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    if let Some(bot_id) = door::platform_bot_of_path(uri.path()).map(str::to_owned) {
        return platform(lease, &bot_id, headers).await;
    }
    let Some(bot_id) = door::bot_of_path(uri.path()).map(str::to_owned) else {
        return not_supported();
    };
    if method != Method::POST && method != Method::GET {
        return error(405, "The Bot API takes POST and GET");
    }
    let (read, uri_copy, headers_copy) = (method == Method::GET, uri.clone(), headers.clone());
    let first = {
        let (lease, bot_id, headers) = (
            lease.clone().lock_owned().await,
            bot_id.clone(),
            headers_copy.clone(),
        );
        tokio::task::spawn_blocking(move || {
            let checked = check(&lease, &bot_id, &headers)?;
            Ok::<_, Box<Response>>(checked)
        })
        .await
    };
    let checked = match first {
        Ok(Ok(checked)) => checked,
        Ok(Err(response)) => return *response,
        Err(_) => return error(503, UNREADABLE),
    };
    if read {
        let held = lease.clone().lock_owned().await;
        return tokio::task::spawn_blocking(move || read_thread(&held, &checked, &uri_copy))
            .await
            .unwrap_or_else(|_| error(503, UNREADABLE));
    }
    drop(checked);
    let body = match to_bytes(body, BODY_LIMIT + 1).await {
        Ok(bytes) if bytes.len() <= BODY_LIMIT => Ok(bytes.to_vec()),
        Ok(_) => Err(413),
        Err(error) if error.to_string().contains("length limit") => Err(413),
        Err(_) => Err(400),
    };
    let held = lease.clone().lock_owned().await;
    tokio::task::spawn_blocking(move || match check(&held, &bot_id, &headers_copy) {
        Ok(checked) => post(checked, &bot_id, &headers_copy, body),
        Err(response) => *response,
    })
    .await
    .unwrap_or_else(|_| error(503, UNREADABLE))
}

pub(super) fn set_base(url: &str) {
    let _ = BASE.set(url.to_owned());
}

/// `botApiEndpoint(webhookIngressStatus().baseUrl, bot)`.
pub(super) fn endpoint(bot: &str) -> String {
    let base = BASE.get().map_or("", String::as_str).trim_end_matches('/');
    format!("{base}/hooks/api/bots/{bot}/messages")
}

/// Whether the bot's engine runs a guest turn without its shell. Only the Claude and Codex drivers are judged; a chat-runtime
/// driver is not, so it reads as unable.
pub(super) fn confines(directory: &File, instance: &str) -> bool {
    let config = super::provider_settings::read_config(directory).unwrap_or_default();
    let driver = omb_backend::engine::provider_fleet::provider_fleet(&config)
        .ok()
        .and_then(|fleet| {
            fleet
                .instances
                .into_iter()
                .find(|entry| entry.id == instance)
                .map(|entry| entry.driver)
        });
    matches!(driver.as_deref(), Some("claudeAgent" | "codex"))
}
