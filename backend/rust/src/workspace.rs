#[cfg(unix)]
mod admin_activity;
#[cfg(unix)]
mod app_triggers;
#[cfg(unix)]
mod audit;
#[cfg(unix)]
mod automation;
#[cfg(unix)]
mod bot_api;
mod bot_api_door;
#[cfg(unix)]
mod bot_profile;
#[cfg(unix)]
mod claude_dispatch;
#[cfg(unix)]
mod claude_turn;
#[cfg(unix)]
mod command_allowlist;
#[cfg(all(unix, feature = "contract-fixture"))]
mod compat;
mod config_audience;
mod edit_request;
#[cfg(all(unix, feature = "contract-fixture"))]
mod fixture_turn;
#[cfg(unix)]
mod folder;
#[cfg(unix)]
pub(crate) mod harness_handoffs;
pub(crate) mod harness_history;
#[cfg(unix)]
pub(crate) mod harness_roster;
#[cfg(unix)]
pub(crate) mod harness_threads;
#[cfg(unix)]
pub(crate) mod history;
#[cfg(all(unix, feature = "companion-direct"))]
pub(crate) mod wired;
#[cfg(unix)]
pub(crate) use history::guard as link_guard;
#[cfg(unix)]
pub(crate) use history::{Freeze, Gate, gate as frozen_gate};
#[cfg(unix)]
mod department_file;
#[cfg(unix)]
mod inbox;
#[cfg(unix)]
mod limit_resets;
#[cfg(unix)]
mod line_language;
#[cfg(unix)]
mod own_home;
mod phone_activity;
#[cfg(unix)]
mod phone_history;
#[cfg(unix)]
mod phone_push;
#[cfg(unix)]
mod phones;
#[cfg(unix)]
mod projection;
#[cfg(unix)]
mod provider_settings;
#[cfg(unix)]
pub(super) mod provider_startup;
#[cfg(unix)]
mod share;
#[cfg(unix)]
pub(super) async fn drain_turns() {
    claude_dispatch::drain().await;
}
mod read_grant;
mod snapshot_cache;
use read_grant::ReadGrant;
#[cfg(unix)]
mod admin_caller;
#[cfg(unix)]
mod admin_routes;
#[cfg(unix)]
mod attachment_storage;
#[cfg(unix)]
mod attachments;
#[cfg(unix)]
pub(super) mod backup_routes;
#[cfg(unix)]
pub(crate) mod bot_files;
mod bot_lifecycle;
#[cfg(unix)]
mod bot_pause;
#[cfg(unix)]
mod calendar_calls;
#[cfg(unix)]
mod collab_gate;
#[cfg(unix)]
mod connectors;
#[cfg(unix)]
mod conversation_cards;
#[cfg(unix)]
mod diagnostics;
#[cfg(unix)]
mod email;
#[cfg(unix)]
mod engine_fill;
#[cfg(unix)]
mod evidence;
#[cfg(unix)]
mod extension_login;
#[cfg(unix)]
mod first_bot;
#[cfg(unix)]
mod github_sign_in;
#[cfg(unix)]
mod google_mcp;
#[cfg(unix)]
mod home_widgets;
#[cfg(unix)]
mod icloud_calendar;
#[cfg(unix)]
mod integration_base;
#[cfg(unix)]
mod integration_http;
#[cfg(unix)]
pub(super) mod maintenance;
#[cfg(unix)]
mod mcp_probe;
#[cfg(unix)]
mod mcp_sign_in;
#[cfg(unix)]
mod mcp_sign_ins;
#[cfg(unix)]
mod outbound;
#[cfg(unix)]
mod postiz;
#[cfg(unix)]
mod published_pages;
#[cfg(unix)]
mod room_writes;
#[cfg(unix)]
mod routines;
#[cfg(unix)]
mod secret_cards;
#[cfg(unix)]
mod shell_reads;
#[cfg(all(unix, feature = "contract-fixture"))]
mod task_writes;
#[cfg(unix)]
mod team_only;
#[cfg(unix)]
mod themes;
#[cfg(unix)]
mod turn_target;
mod turn_text;
#[cfg(unix)]
mod unserved_surfaces;
#[cfg(unix)]
mod usage;
#[cfg(unix)]
mod vault_routes;
#[cfg(unix)]
mod webhooks;
#[cfg(unix)]
mod writable;
#[cfg(unix)]
mod x_connector;

use crate::desktop::{Desktop, FixturePeer};
#[cfg(unix)]
use axum::Extension;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures_util::StreamExt;
#[cfg(all(unix, feature = "companion-direct"))]
use omb_backend::companion::direct::origin::CompanionRead;
#[cfg(unix)]
use omb_backend::companion::scrub;
use omb_backend::events::{BotFrameForm, ReplayBuffer, ReplayFrame, delivers_to};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use snapshot_cache::Snapshot;
use std::io;
#[cfg(feature = "contract-fixture")]
use std::io::{BufRead, Read};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Semaphore, watch};
use tokio::time::{Instant, sleep_until};

#[cfg(all(unix, not(feature = "companion-direct")))]
#[derive(Clone)]
enum CompanionRead {}

#[cfg(feature = "contract-fixture")]
const MAX_FIXTURE_BYTES: u64 = 1024 * 1024;
const DEFAULT_HEARTBEAT: Duration = Duration::from_secs(15);
const MAX_SAFE_SEQUENCE: u64 = (1 << 53) - 1;
const COMPANION_QUEUE_PREFIX: &str = "phone-";
const SNAPSHOT_TAIL: usize = 20;
#[cfg(unix)]
const SNAPSHOT_HISTORY_BYTES: usize = 2 * 1024 * 1024;
#[cfg(unix)]
const DEFAULT_PAGE: usize = 50;
const MESSAGE_PAGE_MAX: usize = 200;

#[cfg(unix)]
fn now_ms() -> io::Result<u64> {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis();
    u64::try_from(at).map_err(io::Error::other)
}

#[cfg(unix)]
fn timestamp(db: &rusqlite::Connection, at: u64) -> io::Result<String> {
    db.query_row(
        "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1 / 1000.0, 'unixepoch')",
        [at],
        |row| row.get(0),
    )
    .map_err(io::Error::other)
}

fn companion_queue_id(id: &str) -> bool {
    id.strip_prefix(COMPANION_QUEUE_PREFIX)
        .is_some_and(|suffix| uuid::Uuid::parse_str(suffix).is_ok())
}

fn companion_queues(queues: &Value) -> Value {
    Value::Object(
        queues
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(thread, items)| {
                let shown: Vec<_> = items
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|item| item["queueId"].as_str().is_some_and(companion_queue_id))
                    .cloned()
                    .collect();
                (!shown.is_empty()).then(|| (thread.clone(), Value::Array(shown)))
            })
            .collect(),
    )
}

#[derive(Deserialize)]
struct Fixture {
    epoch: String,
    snapshot: Map<String, Value>,
}

#[cfg(any(feature = "contract-fixture", test))]
#[derive(Deserialize)]
struct Change {
    snapshot: Map<String, Value>,
    bot: Value,
}

#[cfg(feature = "contract-fixture")]
pub(super) enum Mode {
    Replay(std::path::PathBuf),
    #[cfg(unix)]
    TaskWrites(std::path::PathBuf),
}

#[cfg(feature = "contract-fixture")]
impl Mode {
    pub(super) fn from_env() -> io::Result<Option<Self>> {
        let snapshot = std::env::var_os("OMB_CONTRACT_SNAPSHOT");
        if std::env::var("OMB_CONTRACT_TASK_WRITES").as_deref() != Ok("1") {
            return Ok(snapshot.map(|path| Self::Replay(path.into())));
        }
        if snapshot.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "task fixture loads storage and cannot accept a snapshot file",
            ));
        }
        #[cfg(unix)]
        return std::env::var_os("OMB_DATA_DIR")
            .map(|dir| Some(Self::TaskWrites(dir.into())))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "task fixture requires OMB_DATA_DIR",
                )
            });
        #[cfg(not(unix))]
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "task fixture requires a Unix workspace lease",
        ));
    }
}

/// The first value of each named parameter, as `URLSearchParams.get` reads them; other parameters are ignored.
fn first_values<const N: usize>(raw: Option<&str>, names: [&str; N]) -> [Option<String>; N] {
    let mut found = [(); N].map(|()| None);
    for (key, value) in url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes()) {
        if let Some(at) = names.iter().position(|name| *name == key) {
            found[at].get_or_insert_with(|| value.into_owned());
        }
    }
    found
}

struct SnapshotQuery {
    messages: Option<String>,
    tail: Option<String>,
    open: Option<String>,
}

impl SnapshotQuery {
    fn parse(raw: Option<&str>) -> Self {
        let [messages, tail, open] = first_values(raw, ["messages", "tail", "open"]);
        Self {
            messages,
            tail,
            open,
        }
    }
}

fn message_limit(raw: &str) -> Option<usize> {
    let raw = raw.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'));
    if raw.is_empty() {
        return Some(0);
    }
    let lower = raw.to_ascii_lowercase();
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(digits) = lower.strip_prefix(prefix) {
            if digits.is_empty() {
                return None;
            }
            return digits.chars().try_fold(0usize, |acc, digit| {
                Some((acc * radix as usize + digit.to_digit(radix)? as usize).min(MESSAGE_PAGE_MAX))
            });
        }
    }
    let value: f64 = raw.parse().ok()?;
    (value >= 0.0 && value.fract() == 0.0).then_some(value.min(MESSAGE_PAGE_MAX as f64) as usize)
}

struct ResumeQuery {
    since: Option<String>,
    frames: Option<String>,
    ticket: Option<String>,
}

impl ResumeQuery {
    fn parse(raw: Option<&str>) -> Self {
        let [since, frames, ticket] = first_values(raw, ["since", "frames", "ticket"]);
        Self {
            since,
            frames,
            ticket,
        }
    }
}

#[cfg(all(unix, feature = "data"))]
type BeforeBotFilesRemoved = Box<dyn Fn(&str) + Send + Sync>;

pub(super) struct Workspace {
    epoch: String,
    state: Mutex<OrderedState>,
    updates: watch::Sender<u64>,
    runs: Arc<history::Runs>,
    /// Starts the turns of webhook deliveries; set once the routes that feed it exist.
    #[cfg(unix)]
    automation: std::sync::OnceLock<Arc<automation::Automation>>,
    coordinator: Arc<history::Coordinator>,
    /// The one writer of the bots' memory journals: a second would lose rows and miss changes the first made.
    #[cfg(unix)]
    memory_journal: std::sync::OnceLock<Arc<omb_backend::memory::MemoryJournal>>,
    records: Arc<history::Records>,
    /// Set once the workspace can be written to: what a send of chats to this server merges into.
    writes: std::sync::OnceLock<writable::CloudWrites>,
    /// Runs with a deleted bot's id just before its folders are removed.
    #[cfg(all(unix, feature = "data"))]
    before_bot_files_removed: std::sync::OnceLock<BeforeBotFilesRemoved>,
    whole_listeners: Arc<()>,
    heartbeat: Duration,
    /// The server listens: what asks other places may begin.
    #[cfg(unix)]
    pub(super) listening: tokio::sync::Notify,
}

struct OrderedState {
    snapshot: Snapshot,
    sequence: u64,
    replay: ReplayBuffer,
    whole_skipped_at: u64,
    audience: read_grant::AudienceState,
}

impl Workspace {
    #[cfg(all(unix, feature = "data"))]
    pub(super) fn set_before_bot_files_removed(
        &self,
        close: impl Fn(&str) + Send + Sync + 'static,
    ) -> bool {
        self.before_bot_files_removed.set(Box::new(close)).is_ok()
    }

    #[cfg(unix)]
    pub(super) fn memory_journal(
        &self,
        directory: &std::path::Path,
    ) -> Arc<omb_backend::memory::MemoryJournal> {
        self.memory_journal
            .get_or_init(|| {
                let files = omb_backend::memory::MemoryFiles::new(directory.to_owned());
                Arc::new(omb_backend::memory::MemoryJournal::new(Arc::new(files)))
            })
            .clone()
    }

    #[cfg(unix)]
    pub(super) fn server_listens(&self) {
        self.listening.notify_one();
    }

    #[cfg(unix)]
    pub(super) fn has_bot(&self, id: &str) -> bool {
        self.state
            .lock()
            .expect("workspace lock")
            .snapshot
            .get("bots")
            .and_then(Value::as_array)
            .is_some_and(|bots| bots.iter().any(|bot| bot["id"].as_str() == Some(id)))
    }

    #[cfg(unix)]
    fn publish_provider_refresh(&self, root: &std::fs::File) {
        let Some(config) = provider_settings::read_owner_status(root, Some(self))
            .and_then(config_audience::StandaloneConfig::validate)
        else {
            return;
        };
        let mut state = self.state.lock().expect("workspace lock");
        self.publish_standalone_config(&mut state, config);
    }

    #[cfg(unix)]
    fn publish_standalone_config(
        &self,
        state: &mut OrderedState,
        config: config_audience::StandaloneConfig,
    ) {
        let (owner, client) = config.into_audiences();
        self.append_event(state, "config", owner, Some(client), None, None);
    }

    #[cfg(feature = "contract-fixture")]
    fn open(path: &Path) -> io::Result<Self> {
        let fixture: Fixture = serde_json::from_slice(&read_fixture(std::fs::File::open(path)?)?)?;
        if fixture.epoch.is_empty()
            || !fixture
                .epoch
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid stream epoch",
            ));
        }
        Ok(Self::from_fixture(fixture))
    }

    fn from_fixture(fixture: Fixture) -> Self {
        Self {
            epoch: fixture.epoch,
            state: Mutex::new(OrderedState {
                audience: read_grant::AudienceState::new(&fixture.snapshot),
                snapshot: Snapshot::new(fixture.snapshot),
                sequence: 0,
                replay: ReplayBuffer::default(),
                whole_skipped_at: 0,
            }),
            updates: watch::channel(0).0,
            runs: Arc::default(),
            #[cfg(unix)]
            automation: std::sync::OnceLock::new(),
            coordinator: Arc::default(),
            #[cfg(unix)]
            memory_journal: std::sync::OnceLock::new(),
            records: Arc::default(),
            writes: std::sync::OnceLock::new(),
            #[cfg(all(unix, feature = "data"))]
            before_bot_files_removed: std::sync::OnceLock::new(),
            whole_listeners: Arc::new(()),
            heartbeat: heartbeat_interval(std::env::var("OMB_SSE_HEARTBEAT_MS").ok().as_deref()),
            #[cfg(unix)]
            listening: tokio::sync::Notify::new(),
        }
    }

    #[cfg(any(feature = "contract-fixture", test))]
    fn replace(&self, change: Change) -> u64 {
        let mut state = self.state.lock().expect("workspace lock");
        state.snapshot = Snapshot::new(change.snapshot);
        self.publish(&mut state, change.bot)
    }

    fn publish(&self, state: &mut OrderedState, bot: Value) -> u64 {
        self.publish_frame(state, "bot", json!({ "bot": bot }))
    }

    fn publish_frame(&self, state: &mut OrderedState, kind: &str, payload: Value) -> u64 {
        self.publish_event(state, kind, payload, None, None, None)
    }

    #[cfg(unix)]
    fn change_queue(&self, thread: &str, change: impl FnOnce(&mut Vec<Value>)) {
        let mut state = self.state.lock().expect("workspace lock");
        let queues = state
            .snapshot
            .get_mut("botQueuedMessages")
            .expect("validated queues");
        let before = companion_queues(queues);
        let map = queues.as_object_mut().expect("validated queues");
        let entry = map.entry(thread).or_insert_with(|| json!([]));
        let items = entry.as_array_mut().expect("validated queue");
        change(items);
        if items.is_empty() {
            map.remove(thread);
        }
        let desktop = json!({ "queues": queues });
        let companion = companion_queues(queues);
        self.publish_frame_to(
            &mut state,
            "bot.queued",
            desktop,
            (before != companion).then(|| json!({ "queues": companion })),
        );
    }

    #[cfg(unix)]
    fn publish_frame_to(
        &self,
        state: &mut OrderedState,
        kind: &str,
        payload: Value,
        client: Option<Value>,
    ) -> u64 {
        self.publish_event(state, kind, payload, client, None, None)
    }

    #[cfg(unix)]
    fn publish_thread_change(&self, state: &mut OrderedState, changed: Value, whole: Value) {
        let partial = self.publish_event(
            state,
            "bot",
            json!({ "bot": changed, "tasksPartial": true }),
            None,
            Some(BotFrameForm::Thread),
            None,
        );
        if Arc::strong_count(&self.whole_listeners) > 1 {
            self.publish_event(
                state,
                "bot",
                json!({ "bot": whole }),
                None,
                Some(BotFrameForm::Whole),
                None,
            );
        } else {
            state.whole_skipped_at = partial;
        }
    }

    fn publish_event(
        &self,
        state: &mut OrderedState,
        kind: &str,
        payload: Value,
        client: Option<Value>,
        frames: Option<BotFrameForm>,
        person: Option<String>,
    ) -> u64 {
        let client = client.and_then(|value| {
            if kind == "config" {
                config_audience::client_status(value)
            } else {
                Some(value)
            }
        });
        self.append_event(state, kind, payload, client, frames, person)
    }

    fn append_event(
        &self,
        state: &mut OrderedState,
        kind: &str,
        mut payload: Value,
        client: Option<Value>,
        frames: Option<BotFrameForm>,
        person: Option<String>,
    ) -> u64 {
        let seq = state.sequence + 1;
        state.audience.observe(&state.snapshot, kind, &payload, seq);
        payload["seq"] = json!(seq);
        payload["kind"] = json!(kind);
        state.sequence = seq;
        state.replay.push(ReplayFrame {
            seq,
            kind: kind.to_owned(),
            json: Some(payload.to_string()),
            client_json: client.map(|mut value| {
                value["seq"] = json!(seq);
                value["kind"] = json!(kind);
                value.to_string()
            }),
            payload: Some(Map::new()),
            person,
            frames,
        });
        self.updates.send_replace(seq);
        seq
    }

    fn cursor(&self, sequence: u64) -> String {
        format!("{}:{sequence}", self.epoch)
    }

    fn sequence(&self, cursor: Option<&str>) -> Option<u64> {
        let mut parts = cursor?.split(':');
        if parts.next()? != self.epoch {
            return None;
        }
        let value = omb_backend::js_data::number(parts.next()?);
        (value >= 0.0 && value <= MAX_SAFE_SEQUENCE as f64 && value.fract() == 0.0)
            .then_some(value as u64)
    }

    /// Validated resume origin for a new subscriber. A parseable
    /// `Last-Event-ID` wins over the `since` query; `None` restarts the
    /// subscriber from the latest sequence.
    fn resume_sequence(
        &self,
        state: &OrderedState,
        header: Option<&str>,
        since: Option<&str>,
    ) -> Option<u64> {
        self.sequence(header)
            .or_else(|| self.sequence(since))
            .filter(|&at| state.replay.can_resume_from(at, state.sequence))
    }
}

#[derive(Clone)]
struct FixtureRouter {
    desktop: Arc<Desktop>,
    workspace: Arc<Workspace>,
    stopping: watch::Receiver<()>,
    #[cfg(unix)]
    snapshot_history: Option<SnapshotHistory>,
}

#[cfg(unix)]
#[derive(Clone)]
struct SnapshotHistory {
    history: Arc<history::History>,
    lease: Arc<tokio::sync::Mutex<omb_backend::workspace_lease::WorkspaceLease>>,
}

fn fixture_reader(
    desktop: &Desktop,
    headers: &HeaderMap,
    #[cfg(unix)] companion: Option<Extension<CompanionRead>>,
) -> Result<FixturePeer, crate::desktop::Refusal> {
    #[cfg(unix)]
    if companion.is_some() {
        return Ok(FixturePeer::Companion);
    }
    desktop.authorize_fixture_read(headers)
}

fn workspace_reader(
    app: &FixtureRouter,
    headers: &HeaderMap,
    #[cfg(unix)] companion: Option<Extension<CompanionRead>>,
) -> Result<ReadGrant, Box<Response>> {
    workspace_grant(
        &app.desktop,
        headers,
        #[cfg(unix)]
        false,
        #[cfg(unix)]
        companion,
    )
}

fn workspace_grant(
    desktop: &Desktop,
    headers: &HeaderMap,
    #[cfg(unix)] admin: bool,
    #[cfg(unix)] companion: Option<Extension<CompanionRead>>,
) -> Result<ReadGrant, Box<Response>> {
    #[cfg(unix)]
    if companion.is_some() {
        return Ok(ReadGrant::Companion);
    }
    #[cfg(unix)]
    if let Some(authority) = desktop.session_authority()
        && let Some(session) = authority.read_workspace_session(headers, admin)?
    {
        return Ok(ReadGrant::Session(Box::new(session)));
    }
    fixture_reader(
        desktop,
        headers,
        #[cfg(unix)]
        companion,
    )
    .map(|peer| match peer {
        FixturePeer::Local => ReadGrant::Owner,
        FixturePeer::Companion => ReadGrant::Companion,
    })
    .map_err(|refusal| Box::new(crate::protocol::refusal_response(refusal)))
}

async fn snapshot(
    State(app): State<FixtureRouter>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    #[cfg(unix)] companion: Option<Extension<CompanionRead>>,
) -> Response {
    let query = SnapshotQuery::parse(query.as_deref());
    let reader = match workspace_reader(
        &app,
        &headers,
        #[cfg(unix)]
        companion,
    ) {
        Ok(reader) => reader,
        Err(refusal) => return *refusal,
    };
    let bad_limit = |field| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{field} must be a non-negative whole number") })),
        )
            .into_response()
    };
    let Some(messages) = query
        .messages
        .as_deref()
        .map_or(Some(MESSAGE_PAGE_MAX), message_limit)
    else {
        return bad_limit("messages");
    };
    let Some(tail) = query
        .tail
        .as_deref()
        .map_or(Some(SNAPSHOT_TAIL), message_limit)
    else {
        return bad_limit("tail");
    };
    let query = SnapshotQuery {
        tail: query.tail.filter(|_| query.messages.is_some()),
        ..query
    };
    let tail = if query.tail.is_some() {
        tail
    } else {
        SNAPSHOT_TAIL
    };
    #[cfg(unix)]
    if query.messages.is_none()
        && query.tail.is_none()
        && let Some(source) = app.snapshot_history
    {
        return full_snapshot(app.workspace, source, reader).await;
    }
    if messages <= SNAPSHOT_TAIL && tail >= messages {
        let (mut snapshot, sequence) = {
            let state = app.workspace.state.lock().expect("workspace lock");
            (state.snapshot.with_message_limit(messages), state.sequence)
        };
        return snapshot_response(
            &reader,
            reader.encode(&mut snapshot, sequence, || app.workspace.cursor(sequence)),
        );
    }
    #[cfg(unix)]
    if query.tail.is_none()
        && query.messages.is_some()
        && let Some(source) = app.snapshot_history
    {
        return paged_snapshot(
            app.workspace,
            source,
            reader,
            (messages, messages),
            Default::default(),
        )
        .await;
    }
    #[cfg(unix)]
    if query.tail.is_some()
        && let Some(source) = app.snapshot_history
    {
        let open = query
            .open
            .as_deref()
            .unwrap_or_default()
            .split(',')
            .map(str::to_owned)
            .collect();
        return paged_snapshot(app.workspace, source, reader, (messages, tail), open).await;
    }
    if (messages, tail) != (MESSAGE_PAGE_MAX, SNAPSHOT_TAIL) {
        return StatusCode::NOT_IMPLEMENTED.into_response();
    }
    #[cfg(not(unix))]
    let _ = query.open;
    cached_snapshot(&app.workspace, reader)
}

#[cfg(unix)]
async fn full_snapshot(
    workspace: Arc<Workspace>,
    source: SnapshotHistory,
    reader: ReadGrant,
) -> Response {
    let lease = source.lease.lock_owned().await;
    tokio::task::spawn_blocking(move || {
        let _lease = lease;
        let (mut projection, sequence) = {
            let state = workspace.state.lock().expect("workspace lock");
            ((*state.snapshot).clone(), state.sequence)
        };
        let visibility = reader.visibility(&projection);
        let mut budget = SNAPSHOT_HISTORY_BYTES;
        for key in ["bots", "groups"] {
            let Some(items) = projection.get_mut(key).and_then(Value::as_array_mut) else {
                continue;
            };
            for item in items {
                let visible = item["id"].as_str().is_some_and(|id| match key {
                    "bots" => visibility.bot(id),
                    _ => visibility.group(id),
                });
                let Some(thread) = item["threadId"]
                    .as_str()
                    .filter(|thread| visible && visibility.thread(thread))
                else {
                    continue;
                };
                let Ok(page) = source.history.full_with_budget(thread, &mut budget) else {
                    return reader.response(StatusCode::SERVICE_UNAVAILABLE.into_response());
                };
                item["messages"] = json!(page.messages);
                item["activeLeafId"] = json!(page.active_leaf_id);
                item.as_object_mut()
                    .expect("projected conversation")
                    .remove("hasMore");
            }
        }
        snapshot_response(
            &reader,
            reader.encode(&mut Snapshot::new(projection), sequence, || {
                workspace.cursor(sequence)
            }),
        )
    })
    .await
    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[cfg(unix)]
async fn paged_snapshot(
    workspace: Arc<Workspace>,
    source: SnapshotHistory,
    reader: ReadGrant,
    (messages, tail): (usize, usize),
    open: std::collections::HashSet<String>,
) -> Response {
    const CONVERSATIONS: [&str; 2] = ["bots", "groups"];
    let use_tail = move |key: &str, item: &Value| {
        key == "bots" && tail < messages && item["id"].as_str().is_none_or(|id| !open.contains(id))
    };
    let needs_page = move |item: &Value| {
        item["hasMore"] == true
            && item["messages"]
                .as_array()
                .is_some_and(|rows| rows.len() < messages)
    };
    let default_tail = (messages, tail) == (MESSAGE_PAGE_MAX, SNAPSHOT_TAIL);
    let mut lease = None;
    let (mut snapshot, sequence, visibility) = loop {
        {
            let mut state = workspace.state.lock().expect("workspace lock");
            let sequence = state.sequence;
            let visibility = reader.visibility(&state.snapshot);
            let needs_disk = CONVERSATIONS.iter().any(|&key| {
                state.snapshot[key].as_array().is_some_and(|items| {
                    items.iter().any(|item| {
                        item["id"].as_str().is_some_and(|id| match key {
                            "bots" => visibility.bot(id),
                            _ => visibility.group(id),
                        }) && item["threadId"]
                            .as_str()
                            .is_some_and(|thread| visibility.thread(thread))
                            && needs_page(item)
                    })
                })
            });
            if needs_disk && lease.is_none() {
                lease = source.lease.clone().try_lock_owned().ok();
            }
            if default_tail && (!needs_disk || lease.is_none()) {
                return snapshot_response(
                    &reader,
                    reader.encode(&mut state.snapshot, sequence, || workspace.cursor(sequence)),
                );
            }
            if !needs_disk || lease.is_some() {
                break (
                    state.snapshot.with_message_limit(messages),
                    sequence,
                    visibility,
                );
            }
        }
        lease = Some(source.lease.clone().lock_owned().await);
    };
    tokio::task::spawn_blocking(move || {
        let _lease = lease;
        let mut budget = SNAPSHOT_HISTORY_BYTES;
        for key in CONVERSATIONS {
            let Some(items) = snapshot.get_mut(key).and_then(Value::as_array_mut) else {
                continue;
            };
            for item in items {
                let visible = item["id"].as_str().is_some_and(|id| match key {
                    "bots" => visibility.bot(id),
                    _ => visibility.group(id),
                });
                let Some(thread) = item["threadId"]
                    .as_str()
                    .filter(|thread| visible && visibility.thread(thread))
                else {
                    continue;
                };
                if needs_page(item) {
                    let Ok(Some(page)) = source.history.page_with_budget(
                        thread,
                        messages,
                        history::Anchor::Latest,
                        &mut budget,
                    ) else {
                        if default_tail {
                            return cached_snapshot(&workspace, reader);
                        }
                        return reader.response(StatusCode::SERVICE_UNAVAILABLE.into_response());
                    };
                    item["messages"] = json!(page.messages);
                    item["hasMore"] = json!(page.has_more);
                    item["activeLeafId"] = json!(page.active_leaf_id);
                }
                if use_tail(key, item) {
                    snapshot_cache::hold_bot_tail(item, tail);
                }
            }
        }
        snapshot_response(
            &reader,
            reader.encode(&mut snapshot, sequence, || workspace.cursor(sequence)),
        )
    })
    .await
    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn cached_snapshot(workspace: &Workspace, reader: ReadGrant) -> Response {
    let mut state = workspace.state.lock().expect("workspace lock");
    let sequence = state.sequence;
    snapshot_response(
        &reader,
        reader.encode(&mut state.snapshot, sequence, || workspace.cursor(sequence)),
    )
}

fn snapshot_response(
    reader: &ReadGrant,
    encoded: serde_json::Result<axum::body::Bytes>,
) -> Response {
    reader.response(match encoded {
        Ok(body) => ([(header::CONTENT_TYPE, "application/json")], body).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    })
}

fn heartbeat_interval(configured: Option<&str>) -> Duration {
    let Some(raw) = configured else {
        return DEFAULT_HEARTBEAT;
    };
    let raw = raw.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'));
    let digits = |radix| {
        let digits = &raw[2..];
        if digits.starts_with('+') {
            return None;
        }
        u32::from_str_radix(digits, radix).ok().map(f64::from)
    };
    let ms = match raw.as_bytes().get(..2) {
        Some(b"0x" | b"0X") => digits(16),
        Some(b"0o" | b"0O") => digits(8),
        Some(b"0b" | b"0B") => digits(2),
        _ => raw.parse::<f64>().ok(),
    };
    ms.filter(|ms| (1.0..=f64::from(i32::MAX)).contains(ms))
        .map_or(DEFAULT_HEARTBEAT, |ms| Duration::from_millis(ms as u64))
}

/// One frame as a stream carries it: SSE writes it as an event, a WebSocket as `{"id":…,"frame":…}`.
struct Wire {
    id: Option<String>,
    data: String,
    keepalive: bool,
}

impl Wire {
    fn new(id: Option<String>, data: impl Into<String>) -> Self {
        Self {
            id,
            data: data.into(),
            keepalive: false,
        }
    }

    fn event(self) -> Event {
        let mut event = Event::default();
        if let Some(id) = self.id {
            event = event.id(id);
        }
        if self.keepalive {
            event = event.comment("keepalive");
        }
        event.data(self.data)
    }

    #[cfg(feature = "companion-direct")]
    fn message(self) -> String {
        match self.id {
            Some(id) => format!(r#"{{"id":{},"frame":{}}}"#, Value::String(id), self.data),
            None => format!(r#"{{"frame":{}}}"#, self.data),
        }
    }
}

struct Subscriber {
    workspace: Arc<Workspace>,
    updates: watch::Receiver<u64>,
    sequence: u64,
    hello: Option<Wire>,
    whole_listener: Option<Arc<()>>,
    next_heartbeat: Instant,
    reader: ReadGrant,
    person: Option<String>,
    seen: read_grant::Seen,
}

impl Subscriber {
    async fn next(mut self) -> Option<(Wire, Self)> {
        if !self.reader.live() {
            return None;
        }
        if let Some(hello) = self.hello.take() {
            return Some((hello, self));
        }
        loop {
            if !self.reader.live() {
                return None;
            }
            let now = Instant::now();
            self.updates.borrow_and_update();
            let next = {
                let state = self.workspace.state.lock().expect("workspace lock");
                if !state.replay.can_follow_from(self.sequence, state.sequence) {
                    return None;
                }
                if now >= self.next_heartbeat {
                    drop(state);
                    self.next_heartbeat = now + self.workspace.heartbeat;
                    let ping = Wire {
                        keepalive: true,
                        ..Wire::new(None, r#"{"kind":"ping"}"#)
                    };
                    return Some((ping, self));
                }
                let mut next = None;
                for frame in state.replay.after(self.sequence) {
                    self.sequence = frame.seq;
                    if matches!(frame.frames, Some(BotFrameForm::Thread))
                        && self.whole_listener.is_some()
                        || matches!(frame.frames, Some(BotFrameForm::Whole))
                            && self.whole_listener.is_none()
                    {
                        continue;
                    }
                    if !delivers_to(frame.person.as_deref(), self.person.as_deref()) {
                        continue;
                    }
                    let companion_frame = match frame.kind.as_str() {
                        "bot"
                        | "group"
                        | "message"
                        | "message.patch"
                        | "runtime"
                        | "data"
                        | "home-widget.deleted" => true,
                        "bot.queued" | "thread" => frame.client_json.is_some(),
                        _ => false,
                    };
                    if self.reader.companion() && !companion_frame {
                        continue;
                    }
                    let Some(data) = frame.json.as_deref() else {
                        continue;
                    };
                    let id = Some(self.workspace.cursor(frame.seq));
                    #[cfg(unix)]
                    if self.reader.companion() {
                        if matches!(frame.kind.as_str(), "bot.queued" | "thread") {
                            let Some(data) = &frame.client_json else {
                                continue;
                            };
                            next = Some(Wire::new(id, data));
                            break;
                        }
                        let Ok(mut value) = serde_json::from_str(data) else {
                            continue;
                        };
                        scrub(&mut value);
                        next = Some(Wire::new(id, value.to_string()));
                        break;
                    }
                    if self.reader.member() {
                        let data = match frame.client_json.as_deref() {
                            Some(client) => client,
                            None if matches!(frame.kind.as_str(), "config" | "extension-login") => {
                                continue;
                            }
                            None => data,
                        };
                        let Ok(value) = serde_json::from_str(data) else {
                            continue;
                        };
                        let Some(value) = self.reader.visibility(&state.snapshot).frame(
                            value,
                            &mut self.seen,
                            &state.snapshot,
                        ) else {
                            continue;
                        };
                        next = Some(Wire::new(id, value.to_string()));
                    } else {
                        next = Some(Wire::new(id, data));
                    }
                    break;
                }
                next
            };
            if let Some(wire) = next {
                return Some((wire, self));
            }
            tokio::select! {
                update = self.updates.changed() => update.ok()?,
                _ = sleep_until(self.next_heartbeat) => {},
                _ = self.reader.authority_changed() => {},
            }
        }
    }
}

async fn events(
    State(app): State<FixtureRouter>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    #[cfg(feature = "companion-direct")] socket: Result<
        axum::extract::WebSocketUpgrade,
        axum::extract::ws::rejection::WebSocketUpgradeRejection,
    >,
    #[cfg(unix)] companion: Option<Extension<CompanionRead>>,
) -> Response {
    let query = ResumeQuery::parse(query.as_deref());
    #[cfg(unix)]
    let ticket_reader = match query.ticket.as_deref().filter(|ticket| !ticket.is_empty()) {
        Some(ticket) if companion.is_none() => match app.desktop.session_authority() {
            Some(auth) => match auth.read_stream_session(&headers, ticket) {
                Ok(grant) => Some(ReadGrant::Session(Box::new(grant))),
                Err(refusal) => return *refusal,
            },
            None => {
                return crate::protocol::refusal_response(crate::desktop::Refusal::UnknownTicket);
            }
        },
        Some(_) => {
            return crate::protocol::refusal_response(crate::desktop::Refusal::UnknownTicket);
        }
        None => None,
    };
    #[cfg(not(unix))]
    let ticket_reader = if query
        .ticket
        .as_ref()
        .is_some_and(|ticket| !ticket.is_empty())
    {
        return crate::protocol::refusal_response(crate::desktop::Refusal::UnknownTicket);
    } else {
        None
    };
    let reader = match ticket_reader {
        Some(grant) => grant,
        None => match workspace_reader(
            &app,
            &headers,
            #[cfg(unix)]
            companion,
        ) {
            Ok(reader) => reader,
            Err(refusal) => return *refusal,
        },
    };
    let workspace = app.workspace;
    let updates = workspace.updates.subscribe();
    let header = headers
        .get_all("last-event-id")
        .iter()
        .map(|line| line.to_str())
        .collect::<Result<Vec<_>, _>>()
        .ok()
        .filter(|lines| !lines.is_empty())
        .map(|lines| lines.join(", "));
    let (sequence, hello, whole_listener) = {
        let state = workspace.state.lock().expect("workspace lock");
        let whole_listener =
            (query.frames.as_deref() != Some("thread")).then(|| workspace.whole_listeners.clone());
        let resume = workspace
            .resume_sequence(&state, header.as_deref(), query.since.as_deref())
            .filter(|&sequence| whole_listener.is_none() || sequence >= state.whole_skipped_at)
            .filter(|&sequence| {
                !reader.member()
                    || sequence > state.audience.changed_at
                    || state.audience.changed_at == 0
            });
        let hello = Wire::new(None, json!({
            "kind": "hello", "cursor": workspace.cursor(state.sequence), "resumed": resume.is_some(),
        }).to_string());
        (resume.unwrap_or(state.sequence), hello, whole_listener)
    };
    let person = reader.person();
    let seen = reader
        .visibility(&workspace.state.lock().expect("workspace lock").snapshot)
        .seen();
    let subscriber = Subscriber {
        next_heartbeat: Instant::now() + workspace.heartbeat,
        workspace,
        updates,
        sequence,
        hello: Some(hello),
        whole_listener,
        reader,
        person,
        seen,
    };
    let mut stopping = app.stopping;
    #[cfg(feature = "companion-direct")]
    if is_upgrade(&headers) {
        if !subscriber.reader.cookie_session()
            || !crate::standalone_sessions::from_own_page(&headers)
        {
            return StatusCode::FORBIDDEN.into_response();
        }
        let protocol = match handshake(&headers) {
            Ok(protocol) => protocol,
            Err(refusal) => return *refusal,
        };
        return match socket {
            Ok(socket) => socket
                .protocols(protocol)
                .max_message_size(SOCKET_MAX_PAYLOAD)
                .max_frame_size(SOCKET_MAX_PAYLOAD)
                .on_upgrade(move |socket| serve_socket(socket, subscriber, stopping)),
            Err(_) => StatusCode::BAD_REQUEST.into_response(),
        };
    }
    let stream = futures_util::stream::unfold(subscriber, Subscriber::next)
        .map(|wire| Ok::<_, std::convert::Infallible>(wire.event()))
        .take_until(async move {
            let _ = stopping.changed().await;
        });
    let mut response = Sse::new(stream).into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
}

/// Pinned Node's `ws` server refuses a client message past this many bytes.
#[cfg(feature = "companion-direct")]
const SOCKET_MAX_PAYLOAD: usize = 128;

/// What makes Node's HTTP server hand a request to its `upgrade` handler.
#[cfg(feature = "companion-direct")]
fn is_upgrade(headers: &HeaderMap) -> bool {
    headers.contains_key(axum::http::header::UPGRADE)
        && headers
            .get_all(axum::http::header::CONNECTION)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .any(|token| token.trim().eq_ignore_ascii_case("upgrade"))
}

/// `ws`'s handshake checks, in its order: the subprotocol it would pick, or its refusal.
#[cfg(feature = "companion-direct")]
fn handshake(headers: &HeaderMap) -> Result<Option<String>, Box<Response>> {
    use axum::http::header::{CONNECTION, CONTENT_LENGTH, CONTENT_TYPE};
    let refuse = |message: &'static str, version: bool| {
        let mut response = Response::new(axum::body::Body::from(message));
        *response.status_mut() = StatusCode::BAD_REQUEST;
        let fields = response.headers_mut();
        fields.insert(CONNECTION, HeaderValue::from_static("close"));
        fields.insert(CONTENT_TYPE, HeaderValue::from_static("text/html"));
        fields.insert(CONTENT_LENGTH, HeaderValue::from(message.len()));
        if version {
            fields.insert("sec-websocket-version", HeaderValue::from_static("13, 8"));
        }
        Box::new(response)
    };
    let text = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    if !text("upgrade").is_some_and(|value| value.eq_ignore_ascii_case("websocket")) {
        return Err(refuse("Invalid Upgrade header", false));
    }
    let key = text("sec-websocket-key").unwrap_or_default().as_bytes();
    if key.len() != 24
        || !key.ends_with(b"==")
        || !key[..22]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
    {
        return Err(refuse("Missing or invalid Sec-WebSocket-Key header", false));
    }
    if !matches!(
        text("sec-websocket-version").map(omb_backend::js_data::number),
        Some(13.0 | 8.0)
    ) {
        return Err(refuse(
            "Missing or invalid Sec-WebSocket-Version header",
            true,
        ));
    }
    let offered = headers
        .get_all("sec-websocket-protocol")
        .iter()
        .map(|value| value.to_str().unwrap_or("\u{0}"))
        .collect::<Vec<_>>();
    if offered.is_empty() {
        return Ok(None);
    }
    let offered = offered.join(", ");
    let mut tokens = Vec::<&str>::new();
    for token in offered
        .split(',')
        .map(|token| token.trim_matches([' ', '\t']))
    {
        let valid = !token.is_empty()
            && token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte));
        if !valid || tokens.contains(&token) {
            return Err(refuse("Invalid Sec-WebSocket-Protocol header", false));
        }
        tokens.push(token);
    }
    Ok(tokens.first().map(|token| (*token).to_owned()))
}

/// Frames until the stream ends; anything the client sends ends it, as on pinned Node. The socket is dropped without a
/// closing frame, as `terminate()` does there.
#[cfg(feature = "companion-direct")]
async fn serve_socket(
    mut socket: axum::extract::ws::WebSocket,
    subscriber: Subscriber,
    mut stopping: watch::Receiver<()>,
) {
    use axum::extract::ws::Message;
    let mut frames = Box::pin(futures_util::stream::unfold(subscriber, Subscriber::next));
    loop {
        let wire = tokio::select! {
            biased;
            _ = stopping.changed() => return,
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                Some(Ok(Message::Close(_))) => {
                    let _ = futures_util::SinkExt::flush(&mut socket).await;
                    return;
                }
                Some(Err(error)) if error.to_string().contains("Space limit exceeded") => {
                    let too_big = axum::extract::ws::CloseFrame { code: 1009, reason: "".into() };
                    let _ = socket.send(Message::Close(Some(too_big))).await;
                    return;
                }
                _ => return,
            },
            wire = frames.next() => match wire {
                Some(wire) => wire,
                None => return,
            },
        };
        tokio::select! {
            biased;
            _ = stopping.changed() => return,
            sent = socket.send(Message::Text(wire.message().into())) => if sent.is_err() { return },
        }
    }
}

#[cfg(feature = "contract-fixture")]
fn read_fixture(reader: impl Read) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    reader.take(MAX_FIXTURE_BYTES + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX_FIXTURE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "fixture exceeds size limit",
        ));
    }
    Ok(data)
}

#[cfg(feature = "contract-fixture")]
pub(super) fn router(
    desktop: Arc<Desktop>,
    mode: Mode,
    stopping: watch::Receiver<()>,
) -> io::Result<Router> {
    match mode {
        Mode::Replay(path) => {
            let app = FixtureRouter {
                desktop,
                workspace: Arc::new(Workspace::open(&path)?),
                stopping,
                #[cfg(unix)]
                snapshot_history: None,
            };
            start_replay_fixture(&app.workspace)?;
            Ok(read_router(app))
        }
        #[cfg(unix)]
        Mode::TaskWrites(directory) => task_writes::router(desktop, &directory, stopping),
    }
}

fn read_router(app: FixtureRouter) -> Router {
    Router::new()
        .route("/api/bots", get(snapshot))
        .route("/api/events", get(events))
        .with_state(app)
}

#[cfg(unix)]
fn owned_read_router(
    desktop: Arc<Desktop>,
    stopping: watch::Receiver<()>,
    fixture: Fixture,
    history: Arc<history::History>,
    lease: Arc<tokio::sync::Mutex<omb_backend::workspace_lease::WorkspaceLease>>,
) -> (FixtureRouter, Router) {
    let app = FixtureRouter {
        desktop,
        stopping,
        workspace: Arc::new(Workspace::from_fixture(fixture)),
        snapshot_history: Some(SnapshotHistory {
            history: history.clone(),
            lease: lease.clone(),
        }),
    };
    let routes = read_router(app.clone()).merge(history::router(app.clone(), history, lease));
    (app, routes)
}

/// SQLite rolls back a hot journal on the first read even under `query_only`.
#[cfg(unix)]
fn refuse_unsettled_databases(directory: &Path) -> io::Result<()> {
    for name in ["registry.db", "messages.db"] {
        let unsettled = std::fs::symlink_metadata(directory.join(name))
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
            || history::exists(&directory.join(format!("{name}-journal")))?;
        if unsettled {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported workspace layout: {name} is a link or has a rollback journal"),
            ));
        }
    }
    Ok(())
}

#[cfg(unix)]
#[derive(Clone)]
pub(super) struct HarnessLink {
    pub(super) capabilities: Arc<omb_backend::harness_mcp::Capabilities>,
    pub(super) url: String,
}

#[cfg(unix)]
pub(super) async fn owned_reads(
    desktop: Arc<Desktop>,
    lease: Arc<tokio::sync::Mutex<omb_backend::workspace_lease::WorkspaceLease>>,
    stopping: watch::Receiver<()>,
    logins: Arc<provider_startup::CodexLogins>,
    harness: HarnessLink,
) -> io::Result<(Router, Option<Arc<Workspace>>)> {
    let mut held = lease.clone().lock_owned().await;
    let directory = held.directory();
    let data_dir = directory.to_path_buf();
    let automation = automation::Automation::new(desktop.clone(), lease.clone());
    let mcp_sign_ins = Arc::new(omb_backend::mcp_oauth::disk::McpSignIns::new(
        omb_backend::mcp_oauth::sealed::at_start(),
    ));
    let settings = phone_activity::router(desktop.clone(), lease.clone())
        .merge(phone_push::router(
            desktop.clone(),
            lease.clone(),
            phone_push::service(directory.to_path_buf()),
        ))
        .merge(phones::router(
            desktop.clone(),
            lease.clone(),
            phones::service(directory.to_path_buf(), stopping.clone()),
        ))
        .merge(limit_resets::router(desktop.clone(), lease.clone()))
        .merge(shell_reads::router(
            desktop.clone(),
            directory.to_path_buf(),
        ))
        .merge(admin_routes::router(desktop.clone()))
        .merge(attachment_storage::router(desktop.clone(), lease.clone()))
        .merge(routines::router(
            desktop.clone(),
            lease.clone(),
            &automation,
        ))
        .merge(webhooks::router(
            desktop.clone(),
            lease.clone(),
            &automation,
        ))
        .merge(calendar_calls::router(desktop.clone(), lease.clone()))
        .merge(app_triggers::router(desktop.clone(), lease.clone()))
        .merge(vault_routes::router(desktop.clone(), lease.clone()))
        .merge(command_allowlist::router(desktop.clone(), lease.clone()))
        .merge(secret_cards::router(desktop.clone(), lease.clone()))
        .merge(email::router(desktop.clone(), directory.to_path_buf()))
        .merge(published_pages::router(desktop.clone(), lease.clone()))
        .merge(google_mcp::router(desktop.clone(), lease.clone()))
        .merge(github_sign_in::router(desktop.clone(), lease.clone()))
        .merge(connectors::router(desktop.clone(), lease.clone()))
        .merge(conversation_cards::router(desktop.clone(), lease.clone()))
        .merge(mcp_sign_in::router(
            desktop.clone(),
            lease.clone(),
            mcp_sign_ins.clone(),
            None,
        ))
        .merge(icloud_calendar::router(desktop.clone(), lease.clone()))
        .merge(postiz::router(
            desktop.clone(),
            lease.clone(),
            directory.to_path_buf(),
            mcp_sign_ins,
        ))
        .merge(x_connector::router(desktop.clone(), lease.clone()))
        .merge(team_only::router(desktop.clone()))
        .merge(evidence::router(desktop.clone(), lease.clone()))
        .merge(unserved_surfaces::router(desktop.clone()));
    let mut present = false;
    for name in [
        "data-format.json",
        "bots.json",
        "registry.db",
        "messages.db",
    ] {
        present |= history::exists(&directory.join(name))?;
    }
    let dispatching = std::env::var("OMB_CLAUDE_DISPATCH").as_deref() == Ok("1");
    if !present && dispatching {
        first_bot::create(directory)?;
    } else if !present {
        drop(held);
        let audit = audit::open_owned(&lease, stopping).await?;
        return Ok((
            settings
                .merge(extension_login::router(desktop.clone(), None))
                .merge(home_widgets::router(desktop.clone(), lease.clone(), None))
                .merge(themes::router(desktop.clone(), lease.clone(), None))
                .merge(diagnostics::router(desktop.clone(), &data_dir, None))
                .merge(usage::router(desktop.clone(), lease.clone(), None))
                .merge(provider_settings::router(
                    desktop.clone(),
                    lease,
                    None,
                    logins,
                ))
                .merge(audit::decision_router(desktop.clone(), audit))
                .merge(share::preview_router(desktop)),
            None,
        ));
    }
    refuse_unsettled_databases(directory)?;
    if omb_backend::registry::needs_format_3_marker(&held)? {
        first_bot::stamp_format(directory, 3)?;
    } else if omb_backend::registry::holds_threads_inline_at_format_3(&held)? {
        first_bot::stamp_format(directory, 2)?;
    }
    let row_backed = std::fs::read_to_string(directory.join("data-format.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).ok())
        .is_some_and(|marker| marker["format"] == 3);
    if row_backed {
        omb_backend::registry::recover_pending_bot_append(&mut held)?;
    }
    if dispatching && let Err(cause) = engine_fill::fill_unset_models(&held).await {
        eprintln!("engines: could not give the new bots a model: {cause}");
    }
    let history = Arc::new(history::History::open(&held)?);
    let (mut fixture, mut roster, mut owners, mut layout) =
        projection::load_read_only(&held, &history)?;
    if std::env::var("OMB_CLAUDE_DISPATCH").as_deref() == Ok("1") {
        let bots = fixture.snapshot["bots"].as_array().expect("projected bots");
        let recovered = history.recover_interrupted_work(&held, |owner, thread| {
            use history::QueueRecovery;
            match projection::owned_task(bots, owner, thread) {
                None => QueueRecovery::MissingThread,
                Some(task) if task["botApi"] == true => QueueRecovery::KeepForNode,
                Some(_) => QueueRecovery::LocalTurn,
            }
        })?;
        if recovered {
            (fixture, roster, owners, layout) = projection::load_read_only(&held, &history)?;
        }
    }
    let inbox = Arc::new(std::sync::RwLock::new(inbox::Inbox::load(
        &held,
        inbox::Roster::new(&roster.bots, &roster.rooms),
    )));
    drop(roster);
    let owners = Arc::new(std::sync::RwLock::new(owners));
    let conversation_writes = dispatching || matches!(&layout, projection::Layout::Settled(_));
    let writer = match layout {
        projection::Layout::Settled(rows) => {
            let messages = history::MessageWriter::open(&rows, &held)?;
            Some((rows, messages))
        }
        projection::Layout::Inline => {
            let rows = projection::SettledRows::inline();
            let messages = history::MessageWriter::open(&rows, &held)?;
            Some((rows, messages))
        }
    };
    drop(held);
    let audit = audit::open_owned(&lease, stopping.clone()).await?;
    let pending = Arc::new(Semaphore::new(writable::MAX_PENDING_WRITES));
    let (app, routes) =
        owned_read_router(desktop, stopping, fixture, history.clone(), lease.clone());
    let workspace = app.workspace.clone();
    let _ = workspace.automation.set(automation);
    let mut routes = routes
        .merge(settings)
        .merge(extension_login::router(
            app.desktop.clone(),
            Some(workspace.clone()),
        ))
        .merge(home_widgets::router(
            app.desktop.clone(),
            lease.clone(),
            Some(workspace.clone()),
        ))
        .merge(provider_settings::router(
            app.desktop.clone(),
            lease.clone(),
            Some(workspace.clone()),
            logins,
        ))
        .merge(audit::decision_router(app.desktop.clone(), audit.clone()))
        .merge(themes::router(
            app.desktop.clone(),
            lease.clone(),
            Some(workspace.clone()),
        ))
        .merge(diagnostics::router(
            app.desktop.clone(),
            &data_dir,
            Some(workspace.clone()),
        ))
        .merge(usage::router(
            app.desktop.clone(),
            lease.clone(),
            Some(workspace.clone()),
        ))
        .merge(inbox::router(app.clone(), history.clone(), inbox.clone()))
        .merge(history::search::router(
            app.clone(),
            history.clone(),
            lease.clone(),
            owners.clone(),
        ));
    if let Some((rows, messages)) = writer {
        routes = routes.merge(attachments::router(
            app.desktop.clone(),
            &data_dir,
            history.clone(),
            lease.clone(),
        ));
        if conversation_writes {
            routes = routes.merge(bot_api::router(
                app.clone(),
                audit.clone(),
                lease.clone(),
                pending.clone(),
            ));
        }
        let share_pending = pending.clone();
        let writable = Arc::new(writable::WritableWorkspace::new(
            rows,
            messages,
            lease,
            pending,
            audit.clone(),
        ));
        let conversations = writable::ConversationWrites::new(
            app,
            history,
            writable,
            writable::Followers {
                inbox: Some(inbox),
                search: Some(owners),
            },
        );
        let _ = workspace.writes.set(conversations.cloud());
        routes = routes
            .merge(share::router(
                conversations.app.clone(),
                conversations.writable.lease.clone(),
                share_pending,
                Some(conversations.clone()),
            ))
            .merge(bot_profile::router(conversations.clone()))
            .merge(room_writes::router(conversations.clone()))
            .merge(writable::task_create::router(conversations.clone()))
            .merge(writable::task_fork::router(conversations.clone()))
            .merge(writable::reactions::router(conversations.clone()))
            .merge(writable::draft_block::router(conversations.clone()));
        routes = if conversation_writes {
            routes
                .merge(turn_target::receipt_router(
                    conversations.clone(),
                    audit,
                    harness,
                ))
                .merge(writable::router(conversations))
        } else {
            routes
                .merge(writable::thread_router(conversations.clone()))
                .merge(bot_lifecycle::router(conversations, None))
        };
    } else {
        routes = routes.merge(share::preview_router(app.desktop.clone()));
    }
    Ok((routes, Some(workspace)))
}

#[cfg(feature = "contract-fixture")]
fn start_replay_fixture(workspace: &Arc<Workspace>) -> io::Result<()> {
    let producer = Arc::clone(workspace);
    std::thread::Builder::new()
        .name("fixture-events".into())
        .spawn(move || {
            let mut input = io::BufReader::new(io::stdin().lock());
            loop {
                let mut frame = Vec::new();
                let read = (&mut input)
                    .take(MAX_FIXTURE_BYTES + 1)
                    .read_until(b'\n', &mut frame);
                if !matches!(read, Ok(1..))
                    || frame.len() as u64 > MAX_FIXTURE_BYTES
                    || frame.last() != Some(&b'\n')
                {
                    break;
                }
                let Ok(change) = serde_json::from_slice(&frame) else {
                    break;
                };
                let seq = producer.replace(change);
                println!("fixture sequence {seq}");
            }
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn provider_refresh_with_incomplete_status_leaves_replay_unchanged() {
        let directory = tempfile::tempdir().unwrap();
        let root = std::fs::File::open(directory.path()).unwrap();
        let workspace = Workspace::from_fixture(Fixture {
            epoch: "refresh".into(),
            snapshot: Map::new(),
        });
        std::fs::write(directory.path().join("config.json"), b"invalid").unwrap();
        workspace.publish_provider_refresh(&root);
        let state = workspace.state.lock().unwrap();
        assert_eq!(state.sequence, 0);
        assert_eq!(state.replay.iter().count(), 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn scoped_sessions_read_narrowed_snapshots_and_idle_streams_end_on_revoke() {
        use axum::{
            body::{Body, to_bytes},
            http::Request,
        };
        use tower::ServiceExt;

        let directory = tempfile::tempdir().unwrap();
        let desktop = Arc::new(Desktop::for_fixture_test([b'a'; 43]));
        let (authority, token, id) = crate::standalone_sessions::StandaloneAuth::read_test_session(
            desktop.clone(),
            directory.path(),
        );
        desktop.bind_sessions(&authority).unwrap();
        let (_running, stopping) = watch::channel(());
        let app = FixtureRouter {
            desktop,
            workspace: Arc::new(Workspace::from_fixture(Fixture {
                epoch: "session".into(),
                snapshot: serde_json::from_value(json!({
                    "bots": [
                        {"id":"public", "threadId":"public-chat", "messages":[], "tasks":[], "vpsAlias":"private-ssh"},
                        {"id":"secret", "threadId":"secret-chat", "messages":[], "tasks":[], "visibility":"admins"}
                    ],
                    "groups":[], "computerControl":{"public":{},"secret":{}},
                    "botQueuedMessages":{"public-chat":[],"secret-chat":[{"text":"classified"}]}
                })).unwrap(),
            })),
            stopping,
            snapshot_history: None,
        };
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        std::fs::write(directory.path().join(inbox::FILE), serde_json::to_vec(&json!({ "version":1,"seenAsks":[],"lines":[
            {"id":"public-notice","botId":"public","threadId":"public-chat","kind":"message","from":"Public","text":"hello","at":at},
            {"id":"secret-notice","botId":"secret","threadId":"secret-chat","kind":"message","from":"Secret","text":"classified inbox","at":at}
        ]})).unwrap()).unwrap();
        let lease =
            omb_backend::workspace_lease::WorkspaceLease::acquire(directory.path()).unwrap();
        let history = Arc::new(history::History::open(&lease).unwrap());
        let inbox = {
            let state = app.workspace.state.lock().unwrap();
            let roster = inbox::Roster::new(
                state.snapshot["bots"].as_array().unwrap(),
                state.snapshot["groups"].as_array().unwrap(),
            );
            Arc::new(std::sync::RwLock::new(inbox::Inbox::load(&lease, roster)))
        };
        let workspace = app.workspace.clone();
        let routes = read_router(app.clone())
            .merge(inbox::router(app.clone(), history.clone(), inbox))
            .merge(history::router(
                app,
                history,
                Arc::new(tokio::sync::Mutex::new(lease)),
            ));
        let request = |path: &str, credential: Option<&str>| {
            let mut request = Request::builder()
                .uri(path)
                .header(header::HOST, "127.0.0.1");
            if let Some(token) = credential {
                request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
            }
            request.body(Body::empty()).unwrap()
        };
        let response = routes
            .clone()
            .oneshot(request("/api/bots", Some(&token)))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(body["bots"].as_array().unwrap().len(), 1);
        assert_eq!(body["bots"][0]["id"], "public");
        let body = body.to_string();
        assert!(!body.contains("secret"));
        assert!(!body.contains("private-ssh"));
        let owner = routes
            .clone()
            .oneshot(request("/api/bots", None))
            .await
            .unwrap();
        assert_eq!(owner.status(), StatusCode::OK);
        let owner: Value =
            serde_json::from_slice(&to_bytes(owner.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(owner["bots"].as_array().unwrap().len(), 2);
        for path in [
            "/api/bots/secret",
            "/api/threads/secret-chat/messages",
            "/api/threads/secret-chat/messages/msg/image",
            "/api/threads/secret-chat/messages/msg/tool",
        ] {
            assert_eq!(
                routes
                    .clone()
                    .oneshot(request(path, Some(&token)))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::NOT_FOUND,
                "{path}"
            );
        }
        for (path, expected) in [
            ("/api/inbox", json!({"rows":1})),
            ("/api/inbox/count", json!({"count":1})),
        ] {
            let response = routes
                .clone()
                .oneshot(request(path, Some(&token)))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap())
                    .unwrap();
            assert!(!body.to_string().contains("classified"));
            if path.ends_with("count") {
                assert_eq!(body, expected);
            } else {
                assert_eq!(body["rows"].as_array().unwrap().len(), 1);
            }
        }
        let response = routes
            .clone()
            .oneshot(request("/api/events", Some(&token)))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut stream = response.into_body().into_data_stream();
        let hello = stream.next().await.unwrap().unwrap();
        assert!(std::str::from_utf8(&hello).unwrap().contains("hello"));
        {
            let mut state = workspace.state.lock().unwrap();
            workspace.publish_frame(&mut state, "extension-login", json!({}));
        }
        let mut pending = tokio::spawn(async move { stream.next().await });
        assert!(
            tokio::time::timeout(Duration::from_millis(25), &mut pending)
                .await
                .is_err()
        );
        authority.revoke_read_test_session(&id);
        assert!(
            tokio::time::timeout(Duration::from_secs(1), pending)
                .await
                .unwrap()
                .unwrap()
                .is_none()
        );
        assert_eq!(
            routes
                .oneshot(request("/api/bots", Some(&token)))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_empty_workspace_keeps_the_callers_lease_without_mounting_roster_reads() {
        use omb_backend::workspace_lease::WorkspaceLease;
        use tower::ServiceExt;

        let directory = tempfile::tempdir().unwrap();
        let lease = Arc::new(tokio::sync::Mutex::new(
            WorkspaceLease::acquire(directory.path()).unwrap(),
        ));
        let (_running, stopping) = watch::channel(());
        let (routes, _) = owned_reads(
            Arc::new(Desktop::for_fixture_test([b'a'; 43])),
            lease.clone(),
            stopping,
            Arc::default(),
            HarnessLink {
                capabilities: Arc::default(),
                url: "http://127.0.0.1:1".into(),
            },
        )
        .await
        .unwrap();
        let response = routes
            .oneshot(
                axum::http::Request::builder()
                    .uri("/api/bots")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(WorkspaceLease::acquire(directory.path()).is_err());
        assert!(lease.try_lock().is_ok());
        drop(lease);
        WorkspaceLease::acquire(directory.path()).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_snapshot_that_reads_history_waits_for_the_lease() {
        use axum::{body::Body, http::Request};
        use omb_backend::workspace_lease::WorkspaceLease;
        use tower::ServiceExt;

        let directory = tempfile::tempdir().unwrap();
        let lease = WorkspaceLease::acquire(directory.path()).unwrap();
        let history = Arc::new(history::History::open(&lease).unwrap());
        let lease = Arc::new(tokio::sync::Mutex::new(lease));
        let (_running, stopping) = watch::channel(());
        let bot = json!({"id": "bot", "threadId": "thread", "messages": [], "hasMore": true});
        let (_, routes) = owned_read_router(
            Arc::new(Desktop::for_fixture_test([b'a'; 43])),
            stopping,
            Fixture {
                epoch: "owned".into(),
                snapshot: Map::from_iter([
                    ("bots".into(), json!([bot])),
                    ("groups".into(), json!([])),
                ]),
            },
            history,
            lease.clone(),
        );
        let get = |path: &str| {
            let request = Request::builder()
                .uri(path)
                .header(header::HOST, "127.0.0.1")
                .body(Body::empty())
                .unwrap();
            routes.clone().oneshot(request)
        };
        let writer = lease.clone().lock_owned().await;
        for path in ["/api/bots", "/api/bots?messages=50"] {
            let answer = tokio::time::timeout(Duration::from_millis(200), get(path)).await;
            assert!(answer.is_err(), "{path} answered while a writer ran");
        }
        let cached = get("/api/bots?messages=200&tail=20").await.unwrap();
        assert_eq!(cached.status(), StatusCode::OK);
        drop(writer);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn owned_read_router_holds_the_lease_and_mounts_only_reads() {
        use axum::{body::Body, http::Request};
        use omb_backend::workspace_lease::WorkspaceLease;
        use tower::ServiceExt;

        let directory = tempfile::tempdir().unwrap();
        let lease = WorkspaceLease::acquire(directory.path()).unwrap();
        let history = Arc::new(history::History::open(&lease).unwrap());
        let (_running, stopping) = watch::channel(());
        let (app, routes) = owned_read_router(
            Arc::new(Desktop::for_fixture_test([b'a'; 43])),
            stopping,
            Fixture {
                epoch: "owned".into(),
                snapshot: Map::from_iter([
                    ("bots".into(), json!([])),
                    ("groups".into(), json!([])),
                ]),
            },
            history,
            Arc::new(tokio::sync::Mutex::new(lease)),
        );
        drop(app);
        assert!(WorkspaceLease::acquire(directory.path()).is_err());
        for (method, path, status) in [
            ("GET", "/api/bots?messages=50", StatusCode::OK),
            ("GET", "/api/notifications", StatusCode::OK),
            ("POST", "/api/bots", StatusCode::METHOD_NOT_ALLOWED),
            ("POST", "/api/bots/example/tasks", StatusCode::NOT_FOUND),
            ("POST", "/api/bots/example/messages", StatusCode::NOT_FOUND),
            (
                "POST",
                "/__contract/companion/pairing",
                StatusCode::NOT_FOUND,
            ),
        ] {
            let request = Request::builder()
                .method(method)
                .uri(path)
                .header(header::HOST, "127.0.0.1")
                .body(Body::empty())
                .unwrap();
            assert_eq!(
                routes.clone().oneshot(request).await.unwrap().status(),
                status,
                "{method} {path}"
            );
        }
        drop(routes);
        WorkspaceLease::acquire(directory.path()).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn owned_reads_settle_a_bot_append_that_a_kill_interrupted() {
        use axum::{body::Body, http::Request};
        use omb_backend::registry::{BotDraft, ModelChoice, add_personal_bots};
        use omb_backend::workspace_lease::WorkspaceLease;
        use tower::ServiceExt;

        let directory = tempfile::tempdir().unwrap();
        let seeded = std::process::Command::new("node")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", directory.path())
            .env("OMB_DATA_DIR", directory.path())
            .env("OMB_THREAD_ROWS", "off")
            .arg(crate::test_upstream::root().join("backend/rust/tests/fixtures/task-rollback.mjs"))
            .arg(directory.path())
            .args(["seed", ""])
            .output()
            .unwrap();
        assert!(
            seeded.status.success(),
            "{}",
            String::from_utf8_lossy(&seeded.stderr)
        );
        let mut lease = WorkspaceLease::acquire(directory.path()).unwrap();
        let registry = rusqlite::Connection::open(directory.path().join("registry.db")).unwrap();
        // Rejecting the journal's removal leaves what a kill between the roster publish and it leaves.
        registry
            .execute_batch(
                "CREATE TRIGGER keep_journal BEFORE DELETE ON registry_meta WHEN OLD.key = 'undo'
                 BEGIN SELECT RAISE(ABORT, 'interrupted'); END",
            )
            .unwrap();
        let draft = BotDraft {
            name: "Interrupted",
            title: "Helper",
            description: "Appended just before the kill",
            soul: "Stay small.",
            color: "purple",
            mascot_expression: None,
            mascot_body: None,
            picture: None,
            package: None,
        };
        let model = ModelChoice {
            instance_id: "claude",
            model: "claude-sonnet-5",
        };
        assert!(add_personal_bots(&mut lease, &[draft], &model, Ok).is_err());
        registry.execute_batch("DROP TRIGGER keep_journal").unwrap();
        let journal = || -> u64 {
            registry
                .query_row(
                    "SELECT COUNT(*) FROM registry_meta WHERE key = 'undo'",
                    [],
                    |row| row.get(0),
                )
                .unwrap()
        };
        assert_eq!(journal(), 1);

        let (_running, stopping) = watch::channel(());
        let (routes, _) = owned_reads(
            Arc::new(Desktop::for_fixture_test([b'a'; 43])),
            Arc::new(tokio::sync::Mutex::new(lease)),
            stopping,
            Arc::default(),
            HarnessLink {
                capabilities: Arc::default(),
                url: "http://127.0.0.1:1".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(journal(), 0);
        let response = routes
            .oneshot(
                Request::builder()
                    .uri("/api/bots")
                    .header(header::HOST, "127.0.0.1")
                    .header(header::AUTHORIZATION, format!("Bearer {}", "a".repeat(43)))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&body).contains("Interrupted"));
    }

    #[test]
    fn heartbeat_intervals_match_node_timer_bounds() {
        for (raw, ms) in [
            ("1", 1),
            ("250.9", 250),
            ("2.5e2", 250),
            ("\u{feff}0x32 ", 50),
            ("0O62", 50),
            ("0b110010", 50),
            ("2147483647", 2_147_483_647),
        ] {
            assert_eq!(heartbeat_interval(Some(raw)), Duration::from_millis(ms));
        }
        for invalid in ["0.5", "0x+32", "2147483647.1", "Infinity", "NaN", ""] {
            assert_eq!(heartbeat_interval(Some(invalid)), DEFAULT_HEARTBEAT);
        }
        assert_eq!(heartbeat_interval(None), DEFAULT_HEARTBEAT);
    }

    #[tokio::test]
    async fn stalled_subscriber_ends_when_replay_evicts_its_cursor() {
        let workspace = Arc::new(Workspace::from_fixture(Fixture {
            epoch: "fixture".into(),
            snapshot: Map::new(),
        }));
        let stalled = Subscriber {
            workspace: workspace.clone(),
            updates: workspace.updates.subscribe(),
            sequence: 0,
            hello: None,
            whole_listener: Some(workspace.whole_listeners.clone()),
            next_heartbeat: Instant::now() + DEFAULT_HEARTBEAT,
            reader: ReadGrant::Owner,
            person: None,
            seen: read_grant::Seen::default(),
        };
        let send = |name: &str| {
            workspace.replace(Change {
                snapshot: Map::new(),
                bot: json!({ "id": "fixture-bot", "name": name }),
            });
        };
        for _ in 0..1_000 {
            send("short");
        }
        let (_, stalled) = tokio::time::timeout(Duration::from_secs(1), stalled.next())
            .await
            .expect("a frame is waiting")
            .expect("many small frames do not cut a stream loose");
        assert_eq!(stalled.sequence, 1);
        let long = "x".repeat(1024 * 1024);
        for _ in 0..5 {
            send(&long);
        }
        let next = tokio::time::timeout(Duration::from_secs(1), stalled.next())
            .await
            .expect("expired subscriber must terminate before waiting on a new update");
        assert!(next.is_none());
    }

    #[test]
    fn snapshot_bytes_stay_separate_and_follow_updates() {
        let workspace = Workspace::from_fixture(Fixture {
            epoch: "fixture".into(),
            snapshot: serde_json::from_value(json!({
                "bots": [{ "name": "Before", "resumeCursors": { "private": "cursor" } }],
                "botQueuedMessages": { "thread": ["desktop only"] },
            }))
            .unwrap(),
        });
        let mut state = workspace.state.lock().unwrap();
        let cursor = || "fixture:0".to_owned();
        let desktop = state
            .snapshot
            .encode(FixturePeer::Local, 0, cursor)
            .unwrap();
        let companion = state
            .snapshot
            .encode(FixturePeer::Companion, 0, cursor)
            .unwrap();
        let payload = |bytes: &axum::body::Bytes| serde_json::from_slice::<Value>(bytes).unwrap();
        assert_eq!(
            payload(&desktop)["botQueuedMessages"]["thread"],
            json!(["desktop only"])
        );
        let public = payload(&companion);
        assert_eq!(public["botQueuedMessages"], json!({}));
        #[cfg(unix)]
        assert!(public["bots"][0].get("resumeCursors").is_none());
        assert_eq!(public["cursor"], "fixture:0");
        let cached = state
            .snapshot
            .encode(FixturePeer::Companion, 0, || panic!("cache miss"))
            .unwrap();
        assert_eq!(cached.as_ptr(), companion.as_ptr());

        workspace.publish_frame(&mut state, "runtime", json!({}));
        let sequence = state.sequence;
        let next = state
            .snapshot
            .encode(FixturePeer::Companion, sequence, || {
                workspace.cursor(sequence)
            })
            .unwrap();
        assert_eq!(payload(&next)["cursor"], "fixture:1");

        state.snapshot.get_mut("bots").unwrap()[0]["name"] = json!("After");
        let changed = state
            .snapshot
            .encode(FixturePeer::Companion, sequence, || {
                workspace.cursor(sequence)
            })
            .unwrap();
        assert_eq!(payload(&changed)["bots"][0]["name"], "After");
        assert_eq!(payload(&cached)["bots"][0]["name"], "Before");
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn companion_delivers_scrubbed_runtime_delta() {
        use axum::{body::to_bytes, response::IntoResponse};

        let workspace = Arc::new(Workspace::from_fixture(Fixture {
            epoch: "fixture".into(),
            snapshot: Map::new(),
        }));
        let subscriber = Subscriber {
            workspace: workspace.clone(),
            updates: workspace.updates.subscribe(),
            sequence: 0,
            hello: None,
            whole_listener: Some(workspace.whole_listeners.clone()),
            next_heartbeat: Instant::now() + DEFAULT_HEARTBEAT,
            reader: ReadGrant::Companion,
            person: None,
            seen: read_grant::Seen::default(),
        };
        {
            let mut state = workspace.state.lock().unwrap();
            workspace.publish_frame(
                &mut state,
                "runtime",
                json!({ "event": {
                    "type": "content.delta", "threadId": "thread", "turnId": "turn",
                    "streamKind": "assistant_text", "delta": "partial reply",
                    "resumeCursors": "private", "nested": {
                        "sshAlias": "private", "vpsAlias": "private", "vpsAliases": ["private"],
                    },
                }}),
            );
        }
        let (event, subscriber) = tokio::time::timeout(Duration::from_secs(1), subscriber.next())
            .await
            .expect("runtime delta must reach the companion before settlement")
            .expect("the replay must remain open");
        assert_eq!(subscriber.sequence, 1);
        let response = Sse::new(futures_util::stream::once(async {
            Ok::<_, std::convert::Infallible>(event.event())
        }))
        .into_response();
        let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        let data = text
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .unwrap();
        let value: Value = serde_json::from_str(data).unwrap();
        assert_eq!(value["kind"], "runtime");
        assert_eq!(value["event"]["delta"], "partial reply");
        assert_eq!(value["event"]["threadId"], "thread");
        assert_eq!(value["event"]["turnId"], "turn");
        assert!(!text.contains("private"));
    }

    #[tokio::test]
    async fn companion_advances_past_private_and_unclassified_frames() {
        let workspace = Arc::new(Workspace::from_fixture(Fixture {
            epoch: "fixture".into(),
            snapshot: Map::new(),
        }));
        let subscriber = Subscriber {
            workspace: workspace.clone(),
            updates: workspace.updates.subscribe(),
            sequence: 0,
            hello: None,
            whole_listener: Some(workspace.whole_listeners.clone()),
            next_heartbeat: Instant::now() + DEFAULT_HEARTBEAT,
            reader: ReadGrant::Companion,
            person: None,
            seen: read_grant::Seen::default(),
        };
        {
            let mut state = workspace.state.lock().unwrap();
            for (seq, kind, person) in [
                (1, "message", Some("private".to_owned())),
                (2, "runtime", None),
            ] {
                state.sequence = seq;
                state.replay.push(ReplayFrame {
                    seq,
                    kind: kind.into(),
                    json: Some("private payload".into()),
                    client_json: None,
                    payload: None,
                    person,
                    frames: None,
                });
            }
            workspace.publish_frame(&mut state, "message", json!({ "message": "public" }));
            workspace.publish_frame(
                &mut state,
                "home-widget.deleted",
                json!({ "id": "hwOpen0001" }),
            );
        }
        let (_, subscriber) = tokio::time::timeout(Duration::from_secs(1), subscriber.next())
            .await
            .expect("the public frame must reach the companion")
            .expect("the replay must remain open");
        assert_eq!(subscriber.sequence, 3);
        let (wire, _) = tokio::time::timeout(Duration::from_secs(1), subscriber.next())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&wire.data).unwrap(),
            json!({ "kind": "home-widget.deleted", "id": "hwOpen0001", "seq": 4 })
        );
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn resume_uses_the_client_config_and_advances_past_unretained_events() {
        use axum::{body::Body, http::Request};
        use tower::ServiceExt;

        let oracle = tokio::process::Command::new("node")
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../verification/fixtures/config-audience.mjs"),
            )
            .output()
            .await
            .unwrap();
        assert!(
            oracle.status.success(),
            "{}",
            String::from_utf8_lossy(&oracle.stderr)
        );
        let mut pinned: Value = serde_json::from_slice(&oracle.stdout).unwrap();
        assert!(config_audience::StandaloneConfig::validate(pinned["admin"].clone()).is_some());
        for field in pinned["admin"].as_object().unwrap().keys() {
            let mut incomplete = pinned["admin"].clone();
            incomplete.as_object_mut().unwrap().remove(field);
            assert!(
                config_audience::StandaloneConfig::validate(incomplete).is_none(),
                "accepted standalone config without {field}"
            );
        }
        let mut malformed = pinned["admin"].clone();
        malformed["browserProfiles"] = json!({});
        assert!(config_audience::StandaloneConfig::validate(malformed).is_none());
        let fields = omb_backend::settings_status::owner_settings_fields(
            pinned["identity"].as_str().unwrap(),
            |_| None,
        )
        .unwrap();
        let mut owner_status = pinned["admin"].clone();
        for key in [
            "profile",
            "signIn",
            "openaiCompat",
            "live",
            "billing",
            "decisions",
            "localVm",
            "newBots",
            "automaticRecovery",
            "teammateSkills",
            "vps",
            "browserProfiles",
        ] {
            owner_status[key] = fields[key].clone();
        }

        let directory = tempfile::tempdir().unwrap();
        let desktop = Arc::new(Desktop::for_fixture_test([b'a'; 43]));
        let (authority, token, _) = crate::standalone_sessions::StandaloneAuth::read_test_session(
            desktop.clone(),
            directory.path(),
        );
        desktop.bind_sessions(&authority).unwrap();
        let (_running, stopping) = watch::channel(());
        let workspace = Arc::new(Workspace::from_fixture(Fixture {
            epoch: "fixture".into(),
            snapshot: Map::new(),
        }));
        let routes = read_router(FixtureRouter {
            workspace: workspace.clone(),
            desktop,
            stopping,
            snapshot_history: None,
        });
        let subscribe = |path: &str, credential: Option<&str>| {
            let mut request = Request::builder()
                .uri(path)
                .header(header::HOST, "127.0.0.1");
            if let Some(token) = credential {
                request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
            }
            routes.clone().oneshot(request.body(Body::empty()).unwrap())
        };
        let data = async |stream: &mut axum::body::BodyDataStream| {
            let frame = tokio::time::timeout(Duration::from_secs(1), stream.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            String::from_utf8(frame.to_vec()).unwrap()
        };
        let mut live = Vec::new();
        for credential in [Some(token.as_str()), None] {
            let reply = subscribe("/api/events", credential).await.unwrap();
            assert_eq!(reply.status(), StatusCode::OK);
            let mut stream = reply.into_body().into_data_stream();
            assert!(data(&mut stream).await.contains("fixture:0"));
            live.push((credential, stream));
        }
        {
            let mut state = workspace.state.lock().unwrap();
            workspace.publish_frame(&mut state, "screen", json!({ "data": "old-screen" }));
            workspace.publish_event(
                &mut state,
                "config",
                json!({ "sshAlias": "owner-only" }),
                Some(json!({ "sshAlias": "supplied-projection" })),
                None,
                None,
            );
            let config = config_audience::StandaloneConfig::validate(owner_status).unwrap();
            workspace.publish_standalone_config(&mut state, config);
            let mut owner_only = pinned["admin"].clone();
            owner_only["everyBotRules"] = json!("later-owner-only");
            workspace.publish_frame(&mut state, "config", owner_only);
            let mut team = pinned["admin"].clone();
            team["team"] = json!({ "name": "team-owner-only" });
            workspace.publish_event(&mut state, "config", team.clone(), Some(team), None, None);
            workspace.publish_frame(&mut state, "runtime", json!({ "event": "after-config" }));
        }
        for credential in [Some(token.as_str()), None] {
            let reply = subscribe("/api/events?since=fixture:0", credential)
                .await
                .unwrap();
            assert_eq!(reply.status(), StatusCode::OK);
            let mut stream = reply.into_body().into_data_stream();
            assert!(data(&mut stream).await.contains("fixture:6"));
            live.push((credential, stream));
        }
        for scope in ["admin", "client"] {
            pinned[scope]["seq"] = json!(3);
            pinned[scope]["kind"] = json!("config");
        }
        for (credential, mut stream) in live {
            if credential.is_none() {
                assert!(data(&mut stream).await.contains("owner-only"));
            }
            let frame = data(&mut stream).await;
            assert!(frame.contains("fixture:3"));
            let json = frame
                .lines()
                .find_map(|line| line.strip_prefix("data: "))
                .unwrap();
            let received: Value = serde_json::from_str(json).unwrap();
            let scope = if credential.is_none() {
                "admin"
            } else {
                "client"
            };
            assert_eq!(received, pinned[scope]);
            if credential.is_none() {
                assert!(data(&mut stream).await.contains("later-owner-only"));
                assert!(data(&mut stream).await.contains("team-owner-only"));
            }
            assert!(data(&mut stream).await.contains("fixture:6"));
        }
    }

    #[tokio::test]
    async fn person_frames_reach_only_the_named_person() {
        let workspace = Arc::new(Workspace::from_fixture(Fixture {
            epoch: "fixture".into(),
            snapshot: Map::new(),
        }));
        {
            let mut state = workspace.state.lock().expect("workspace lock");
            workspace.publish_frame(&mut state, "bot", json!({ "bot": { "id": "shared" } }));
            for person in ["p_ada", "p_ben"] {
                workspace.publish_event(
                    &mut state,
                    "bot",
                    json!({ "bot": { "id": person } }),
                    None,
                    None,
                    Some(person.to_owned()),
                );
            }
        }
        let subscribe = |person: Option<String>| Subscriber {
            workspace: workspace.clone(),
            updates: workspace.updates.subscribe(),
            sequence: 0,
            hello: None,
            whole_listener: None,
            next_heartbeat: Instant::now() + DEFAULT_HEARTBEAT,
            reader: ReadGrant::Owner,
            person,
            seen: read_grant::Seen::default(),
        };
        for (viewer, first, second) in [
            (None, 1, None),
            (Some("p_ada".to_owned()), 1, Some(2)),
            (Some("p_ben".to_owned()), 1, Some(3)),
        ] {
            let (_, subscriber) =
                tokio::time::timeout(Duration::from_secs(1), subscribe(viewer).next())
                    .await
                    .expect("the shared frame must be delivered")
                    .expect("the replay must remain open");
            assert_eq!(subscriber.sequence, first);
            let timed = tokio::time::timeout(Duration::from_millis(100), subscriber.next()).await;
            match second {
                Some(sequence) => {
                    let (_, subscriber) = timed
                        .expect("the named frame must follow the shared frame")
                        .expect("the replay must remain open");
                    assert_eq!(subscriber.sequence, sequence);
                }
                None => assert!(
                    timed.is_err(),
                    "no person frame may reach an unnamed stream"
                ),
            }
        }
    }

    #[tokio::test]
    async fn parked_streams_wake_only_for_frames_they_may_see() {
        let workspace = Arc::new(Workspace::from_fixture(Fixture {
            epoch: "fixture".into(),
            snapshot: Map::new(),
        }));
        let tip = workspace.state.lock().expect("workspace lock").sequence;
        let subscribe = |person: Option<String>| Subscriber {
            workspace: workspace.clone(),
            updates: workspace.updates.subscribe(),
            sequence: tip,
            hello: None,
            whole_listener: None,
            next_heartbeat: Instant::now() + DEFAULT_HEARTBEAT,
            reader: ReadGrant::Owner,
            person,
            seen: read_grant::Seen::default(),
        };
        for (viewer, own) in [(Some("p_ada".to_owned()), "p_ada"), (None, "shared")] {
            let mut parked = tokio::spawn(subscribe(viewer).next());
            tokio::time::sleep(Duration::from_millis(50)).await;
            {
                let mut state = workspace.state.lock().expect("workspace lock");
                workspace.publish_event(
                    &mut state,
                    "bot",
                    json!({ "bot": { "id": "p_ben" } }),
                    None,
                    None,
                    Some("p_ben".to_owned()),
                );
            }
            assert!(
                tokio::time::timeout(Duration::from_millis(100), &mut parked)
                    .await
                    .is_err(),
                "a frame for another person must not wake this stream"
            );
            parked.abort();
            let tip = workspace.state.lock().expect("workspace lock").sequence;
            let mut parked = tokio::spawn(
                subscribe(match own {
                    "shared" => None,
                    person => Some(person.to_owned()),
                })
                .next(),
            );
            {
                let mut state = workspace.state.lock().expect("workspace lock");
                assert_eq!(tip, state.sequence);
                if own == "shared" {
                    workspace.publish_frame(&mut state, "bot", json!({ "bot": { "id": own } }));
                } else {
                    workspace.publish_event(
                        &mut state,
                        "bot",
                        json!({ "bot": { "id": own } }),
                        None,
                        None,
                        Some(own.to_owned()),
                    );
                }
            }
            let (_, subscriber) = tokio::time::timeout(Duration::from_secs(1), &mut parked)
                .await
                .expect("the matching frame must wake the parked stream")
                .expect("the parked wait must complete")
                .expect("the replay must remain open");
            assert_eq!(
                subscriber.sequence,
                workspace.state.lock().expect("workspace lock").sequence
            );
        }
    }

    #[test]
    fn resume_prefers_last_event_id_and_rejects_uncovered_cursors() {
        let workspace = Workspace::from_fixture(Fixture {
            epoch: "fixture".into(),
            snapshot: Map::new(),
        });
        for _ in 0..2 {
            workspace.replace(Change {
                snapshot: Map::new(),
                bot: json!({ "id": "fixture-bot" }),
            });
        }
        let cursor = workspace.cursor(2);
        let state = workspace.state.lock().unwrap();
        // Mirrors the differential reconnect matrix: an unparseable or
        // foreign-epoch header falls back to `since`, while a parseable
        // future header restarts from the latest sequence.
        assert_eq!(
            workspace.resume_sequence(&state, None, Some(&cursor)),
            Some(2)
        );
        assert_eq!(
            workspace.resume_sequence(&state, Some("unparseable"), Some(&cursor)),
            Some(2)
        );
        assert_eq!(
            workspace.resume_sequence(&state, Some("foreign:2"), Some(&cursor)),
            Some(2)
        );
        assert_eq!(
            workspace.resume_sequence(&state, Some("fixture:0x+fffff"), Some(&cursor)),
            Some(2)
        );
        assert_eq!(
            workspace.resume_sequence(&state, Some("fixture:10002"), Some(&cursor)),
            None
        );
        assert_eq!(
            workspace.resume_sequence(&state, None, Some("foreign:2")),
            None
        );
        assert_eq!(workspace.resume_sequence(&state, None, None), None);
        // A parseable header wins over a parseable query.
        assert_eq!(
            workspace.resume_sequence(&state, Some(&workspace.cursor(1)), Some(&cursor)),
            Some(1)
        );
        // Reconnecting at the latest cursor resumes without replay.
        assert_eq!(
            workspace.resume_sequence(&state, None, Some(&workspace.cursor(2))),
            Some(2)
        );
    }

    #[test]
    fn resume_rejects_a_cursor_pushed_out_of_replay() {
        let workspace = Workspace::from_fixture(Fixture {
            epoch: "fixture".into(),
            snapshot: Map::new(),
        });
        for _ in 0..2 {
            workspace.replace(Change {
                snapshot: Map::new(),
                bot: json!({ "id": "fixture-bot" }),
            });
        }
        let evicted = workspace.cursor(2);
        for _ in 0..501 {
            workspace.replace(Change {
                snapshot: Map::new(),
                bot: json!({ "id": "fixture-bot" }),
            });
        }
        let state = workspace.state.lock().unwrap();
        assert_eq!(
            workspace.resume_sequence(&state, None, Some(&evicted)),
            None
        );
        assert_eq!(
            workspace.resume_sequence(&state, None, Some(&workspace.cursor(503))),
            Some(503)
        );
    }

    #[cfg(feature = "companion-direct")]
    #[test]
    fn a_socket_message_wraps_the_frame_as_pinned_node_does() {
        let with_id = Wire::new(Some("e:3".into()), r#"{"kind":"x"}"#).message();
        assert_eq!(with_id, r#"{"id":"e:3","frame":{"kind":"x"}}"#);
        assert_eq!(
            Wire::new(None, r#"{"kind":"ping"}"#).message(),
            r#"{"frame":{"kind":"ping"}}"#
        );
    }

    #[cfg(feature = "companion-direct")]
    #[test]
    fn a_handshake_is_refused_in_the_order_ws_checks_it() {
        let headers = |pairs: &[(&'static str, &'static str)]| {
            let mut map = HeaderMap::new();
            for (name, value) in pairs {
                map.append(*name, HeaderValue::from_static(value));
            }
            map
        };
        let key = ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==");
        let version = ("sec-websocket-version", "13");
        let upgrade = ("upgrade", "WebSocket");
        let refusal = |pairs: &[(&'static str, &'static str)]| match handshake(&headers(pairs)) {
            Err(response) => response.status().as_u16(),
            Ok(_) => 0,
        };
        assert_eq!(refusal(&[key, version]), 400);
        assert_eq!(refusal(&[upgrade, version]), 400);
        assert_eq!(
            refusal(&[upgrade, key, ("sec-websocket-version", "12")]),
            400
        );
        assert_eq!(
            refusal(&[upgrade, ("sec-websocket-key", "short=="), version]),
            400
        );
        assert_eq!(
            refusal(&[upgrade, key, version, ("sec-websocket-protocol", "a, a")]),
            400
        );
        assert_eq!(
            handshake(&headers(&[
                upgrade,
                key,
                version,
                ("sec-websocket-protocol", "a, b")
            ]))
            .ok()
            .flatten()
            .as_deref(),
            Some("a")
        );
    }
}

#[cfg(test)]
mod properties;
