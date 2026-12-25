use std::path::PathBuf;
use std::sync::{Arc, Weak};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use omb_backend::companion::direct::origin::CompanionRead;
use omb_backend::harness_mcp::{AboutMeWork, MemorySource, Refusal};
use omb_backend::memory::learned::{self, AboutMe};
use omb_backend::memory::routes::{MemoryRoutes, OpensHere, overview_value};
use omb_backend::memory::search::{MemoryIndex, recall};
use omb_backend::memory::store::{Failure, StoreError};
use omb_backend::memory::upkeep::{self, Target, Upkeep};
use omb_backend::memory::{MemoryFiles, MemoryJournal};
use omb_backend::registry::{self, Part};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::card_answer::Caller;
use super::gate::{Gate, Rule, Scope, gate};
use crate::desktop::Desktop;
use crate::workspace::history::cloud_send::config_save;
use crate::workspace::{Workspace, history::Anchor};

const UNREADABLE: &str = "The conversation history could not be read, so no answer is given";
const SOURCE_NAME_MAX: usize = 60;
const RESTRICTED_ROOM: &str = "notes from a room with restricted audiences";
const ALREADY_REMOVED: &str = "That fact was already removed.";
const OPEN_BODY_MAX: usize = 1024 * 1024;
const MAIN_UNKNOWN: &str = "the bot's main conversation could not be read";

/// The bots' memory index in `messages.db`, brought up to date inside the writer's transaction as `syncMemoryIndex` does.
pub(crate) struct MemoryIndexing {
    files: Arc<MemoryFiles>,
    index: MemoryIndex,
}

impl MemoryIndexing {
    pub(crate) fn new(files: Arc<MemoryFiles>) -> Self {
        Self {
            files,
            index: MemoryIndex::default(),
        }
    }

    pub(crate) fn recall(
        &self,
        workspace: &Workspace,
        bot_id: &str,
        fts: &str,
        limit: usize,
    ) -> Result<Vec<Value>, Refusal> {
        let Some(writes) = workspace.writes.get() else {
            return Err(Refusal::Unsupported(
                "searching memory files in a workspace that cannot be written".into(),
            ));
        };
        let today = jiff::tz::TimeZone::system()
            .to_datetime(jiff::Timestamp::now())
            .strftime("%Y-%m-%d")
            .to_string();
        let lease = writes.writable.lease.blocking_lock();
        writes
            .writable
            .messages
            .write(&lease, |db| {
                self.index
                    .sync(db, &self.files, bot_id, &today)
                    .map_err(std::io::Error::other)?;
                recall(db, fts, bot_id, limit).map_err(std::io::Error::other)
            })
            .map_err(|_| Refusal::Unavailable(UNREADABLE))
    }
}

/// What the harness and the Memory panel ask of the workspace about a bot's conversations.
pub(crate) struct WorkspaceMemory {
    workspace: Weak<Workspace>,
    directory: PathBuf,
    files: Arc<MemoryFiles>,
}

impl WorkspaceMemory {
    pub(crate) fn new(
        workspace: Weak<Workspace>,
        directory: PathBuf,
        files: Arc<MemoryFiles>,
    ) -> Self {
        Self {
            workspace,
            directory,
            files,
        }
    }

    fn lists<T>(&self, read: impl FnOnce(&[Value], &[Value]) -> T) -> Option<T> {
        let workspace = self.workspace.upgrade()?;
        let state = workspace.state.lock().expect("workspace lock");
        let list = |key: &str| {
            state
                .snapshot
                .get(key)
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default()
        };
        Some(read(list("bots"), list("groups")))
    }

    fn room_of<'a>(groups: &'a [Value], thread: &str) -> Option<&'a Value> {
        groups.iter().find(|group| {
            group["threadId"] == thread
                || group["tasks"]
                    .as_array()
                    .is_some_and(|tasks| tasks.iter().any(|task| task["threadId"] == thread))
        })
    }

    /// `memoryHomeThread` over the bot's stored record, which keeps the person's main-thread choice.
    fn memory_home(&self, bot_id: &str) -> Option<Option<String>> {
        let bots = registry::read_part(&self.directory, Part::Bots).ok()?;
        let bot = bots.as_array()?.iter().find(|bot| bot["id"] == bot_id)?;
        let tasks: Vec<&Value> = bot["tasks"]
            .as_array()?
            .iter()
            .filter(|task| !truthy(task.get("routineRunId")))
            .collect();
        let chosen = bot["mainThreadChoice"].as_str().filter(|id| !id.is_empty());
        if let Some(chosen) = chosen
            && tasks
                .iter()
                .any(|task| task["threadId"] == chosen && task.get("archivedAt").is_none())
        {
            return Some(Some(chosen.to_owned()));
        }
        let oldest = tasks.iter().fold(None::<&Value>, |oldest, task| {
            match (oldest, task["createdAt"].as_f64()) {
                (Some(kept), Some(at)) if kept["createdAt"].as_f64().is_none_or(|k| at < k) => {
                    Some(task)
                }
                (None, _) => Some(task),
                (kept, _) => kept,
            }
        });
        Some(oldest.and_then(|task| task["threadId"].as_str().map(str::to_owned)))
    }

    fn restricted_room(&self, thread: &str) -> bool {
        self.lists(|bots, groups| {
            Self::room_of(groups, thread).is_some_and(|room| {
                let plain = |bot: &Value| {
                    matches!(bot.get("visibility"), None | Some(Value::Null))
                        || bot["visibility"] == "everyone"
                };
                room.get("audienceFloor")
                    .is_some_and(|floor| !floor.is_null())
                    || room["memberIds"].as_array().is_none_or(|members| {
                        members.iter().any(|id| {
                            bots.iter()
                                .find(|bot| bot["id"] == *id)
                                .is_none_or(|bot| !plain(bot))
                        })
                    })
            })
        })
        .unwrap_or(true)
    }

    pub(super) fn bot_exists(&self, bot_id: &str) -> bool {
        self.lists(|bots, _| bots.iter().any(|bot| bot["id"] == bot_id))
            .unwrap_or(false)
    }

    pub(super) fn owns_thread(&self, bot_id: &str, thread: &str) -> bool {
        self.lists(|bots, _| {
            bots.iter()
                .find(|bot| bot["id"] == bot_id)
                .is_some_and(|bot| {
                    bot["tasks"]
                        .as_array()
                        .is_some_and(|tasks| tasks.iter().any(|task| task["threadId"] == thread))
                })
        })
        .unwrap_or(false)
    }

    pub(super) fn task_title(&self, bot_id: &str, thread: &str) -> Option<String> {
        self.lists(|bots, _| {
            bots.iter()
                .find(|bot| bot["id"] == bot_id)?
                .get("tasks")?
                .as_array()?
                .iter()
                .find(|task| task["threadId"] == thread)?
                .get("title")?
                .as_str()
                .map(str::to_owned)
        })
        .flatten()
    }

    pub(super) fn unported_for(&self, bot_id: &str, thread: &str) -> Option<&'static str> {
        if self.restricted_room(thread) {
            return Some(RESTRICTED_ROOM);
        }
        let in_room = self
            .lists(|_, groups| Self::room_of(groups, thread).is_some())
            .unwrap_or(false);
        (!in_room && self.memory_home(bot_id).is_none()).then_some(MAIN_UNKNOWN)
    }

    /// The bot's stored record, which holds settings that the snapshot leaves out.
    fn stored_bot(&self, bot_id: &str) -> Option<Value> {
        let bots = registry::read_part(&self.directory, Part::Bots).ok()?;
        bots.as_array()?
            .iter()
            .find(|bot| bot["id"] == bot_id)
            .cloned()
    }

    /// The conversation is a routine's or a webhook's run, or its record could not be read.
    fn routine_run(&self, bot_id: &str, thread: &str) -> bool {
        self.stored_bot(bot_id)
            .and_then(|bot| {
                bot["tasks"]
                    .as_array()?
                    .iter()
                    .find(|task| task["threadId"] == thread)
                    .map(|task| truthy(task.get("routineRunId")))
            })
            .unwrap_or(true)
    }

    pub(super) fn scoped(&self, bot_id: &str, thread: &str) -> bool {
        let in_room = self
            .lists(|_, groups| Self::room_of(groups, thread).is_some())
            .unwrap_or(true);
        if in_room || !self.owns_thread(bot_id, thread) {
            return false;
        }
        !self.routine_run(bot_id, thread)
            && self.memory_home(bot_id).flatten().as_deref() != Some(thread)
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(number)) => number.as_f64().is_some_and(|number| number != 0.0),
        Some(_) => true,
    }
}

/// `JSON.stringify` of a name cut at 60 UTF-16 units.
fn short(name: &str) -> String {
    let units: Vec<u16> = name.encode_utf16().collect();
    let cut = if units.len() > SOURCE_NAME_MAX {
        format!("{}…", String::from_utf16_lossy(&units[..SOURCE_NAME_MAX]))
    } else {
        name.to_owned()
    };
    serde_json::to_string(&cut).unwrap_or_default()
}

impl MemorySource for WorkspaceMemory {
    fn files(&self) -> &MemoryFiles {
        &self.files
    }

    fn memory_enabled(&self, bot_id: &str) -> bool {
        self.lists(|bots, _| {
            bots.iter()
                .find(|bot| bot["id"] == bot_id)
                .is_some_and(|bot| bot["memoryEnabled"] != false)
        })
        .unwrap_or(false)
    }

    fn outside_driven(&self, _thread_id: &str) -> bool {
        false
    }

    fn room_can_feed(&self, _bot_id: &str, _thread_id: &str) -> bool {
        true
    }

    fn source_label(&self, bot_id: &str, thread_id: &str) -> String {
        let room = self
            .lists(|_, groups| {
                Self::room_of(groups, thread_id)
                    .map(|room| room["name"].as_str().unwrap_or_default().to_owned())
            })
            .flatten();
        if let Some(name) = room {
            return format!("room {}", short(&name));
        }
        match self.task_title(bot_id, thread_id).filter(|t| !t.is_empty()) {
            Some(title) => format!("chat {}", short(&title)),
            None => format!("thread {thread_id}"),
        }
    }

    fn thread_scoped(&self, bot_id: &str, thread_id: &str) -> bool {
        self.scoped(bot_id, thread_id)
    }

    /// `!room && ownersOwnAsk(activePath)`, and stricter than Node where the newest ask is a teammate's hand-off or came
    /// through the Bot API: that work isn't the person's own ask, whatever they wrote before it.
    fn owners_own_ask(&self, bot_id: &str, thread_id: &str) -> Option<bool> {
        let workspace = self.workspace.upgrade()?;
        if self.lists(|_, groups| Self::room_of(groups, thread_id).is_some())?
            || !self.owns_thread(bot_id, thread_id)
        {
            return Some(false);
        }
        let writes = workspace.writes.get()?;
        let page = writes.history.page(thread_id, 200, Anchor::Latest).ok()??;
        let has_more = page.has_more;
        own_ask(&page.active_branch(), has_more)
    }

    fn automated(&self, bot_id: &str, thread_id: &str) -> bool {
        self.routine_run(bot_id, thread_id)
    }

    fn bot_name(&self, bot_id: &str) -> Option<String> {
        self.lists(|bots, _| {
            bots.iter()
                .find(|bot| bot["id"] == bot_id)?
                .get("name")?
                .as_str()
                .map(str::to_owned)
        })
        .flatten()
    }

    fn with_about_me(&self, work: AboutMeWork<'_>) -> Result<(), Failure> {
        let refused = |status, message: &str| {
            Failure::from(StoreError::new("unavailable", status, message.to_owned()))
        };
        let workspace = self
            .workspace
            .upgrade()
            .ok_or_else(|| refused(503, "The workspace is closing"))?;
        let writes = workspace.writes.get().ok_or_else(|| {
            refused(
                501,
                "changing About me in a workspace that cannot be written is not ported to the Rust backend",
            )
        })?;
        let lease = writes.writable.lease.blocking_lock();
        lease.ensure_current()?;
        let root = lease.open_root()?;
        if !config_save::read_alike(&self.directory, &root)? {
            return Err(refused(
                501,
                "changing About me in a settings file of this shape is not ported to the Rust backend",
            ));
        }
        let mut profile = Profile {
            directory: &self.directory,
            text: config_save::about_me_in(&self.directory),
            saved: false,
        };
        let done = work(&mut profile);
        if profile.saved {
            workspace.publish_provider_refresh(&root);
        }
        done
    }

    fn unported(&self, bot_id: &str, thread_id: &str) -> Option<&'static str> {
        self.unported_for(bot_id, thread_id)
    }
}

/// The server's one About me in `config.json`, held under the workspace lease.
struct Profile<'a> {
    directory: &'a std::path::Path,
    text: String,
    saved: bool,
}

impl AboutMe for Profile<'_> {
    fn text(&self) -> &str {
        &self.text
    }

    fn save(&mut self, text: &str) -> Result<(), Failure> {
        config_save::save_about_me(self.directory, text)?
            .map_err(|refused| StoreError::new("unavailable", 503, refused.0))?;
        self.text = text.to_owned();
        self.saved = true;
        Ok(())
    }
}

/// The newest ask of a branch, read from its end: a person's own line, or one that is not theirs.
fn own_ask(branch: &[Value], has_more: bool) -> Option<bool> {
    for message in branch.iter().rev() {
        if message["roomRequest"]["phase"] == "request" {
            return Some(false);
        }
        if message["role"] == "user" && message["kind"] == "text" {
            return Some(
                !["sender", "peerAsk", "via"]
                    .iter()
                    .any(|mark| truthy(message.get(*mark))),
            );
        }
    }
    (!has_more).then_some(false)
}

/// The one `WorkspaceMemory` the harness and the panel share.
pub(crate) struct SharedMemory(pub(crate) Arc<WorkspaceMemory>);

impl MemorySource for SharedMemory {
    fn files(&self) -> &MemoryFiles {
        self.0.files()
    }
    fn memory_enabled(&self, bot_id: &str) -> bool {
        self.0.memory_enabled(bot_id)
    }
    fn outside_driven(&self, thread_id: &str) -> bool {
        self.0.outside_driven(thread_id)
    }
    fn room_can_feed(&self, bot_id: &str, thread_id: &str) -> bool {
        self.0.room_can_feed(bot_id, thread_id)
    }
    fn source_label(&self, bot_id: &str, thread_id: &str) -> String {
        self.0.source_label(bot_id, thread_id)
    }
    fn thread_scoped(&self, bot_id: &str, thread_id: &str) -> bool {
        self.0.thread_scoped(bot_id, thread_id)
    }
    fn owners_own_ask(&self, bot_id: &str, thread_id: &str) -> Option<bool> {
        self.0.owners_own_ask(bot_id, thread_id)
    }
    fn automated(&self, bot_id: &str, thread_id: &str) -> bool {
        self.0.automated(bot_id, thread_id)
    }
    fn bot_name(&self, bot_id: &str) -> Option<String> {
        self.0.bot_name(bot_id)
    }
    fn with_about_me(&self, work: AboutMeWork<'_>) -> Result<(), Failure> {
        self.0.with_about_me(work)
    }
    fn unported(&self, bot_id: &str, thread_id: &str) -> Option<&'static str> {
        self.0.unported(bot_id, thread_id)
    }
}

enum Class {
    Inner,
    InnerThread(String),
    Upkeep,
    NoSuchBot,
    NotFound,
    Learned,
    NoRoute,
}

fn word(text: &str, max: usize) -> bool {
    !text.is_empty()
        && text.len() <= max
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// Pinned Node's `createBotMemoryRoutes`, `createConversationShareRoutes` order, as one table.
fn classify(method: &Method, path: &str) -> (Option<String>, Class) {
    let get = *method == Method::GET;
    if path == "/api/profile/learned" {
        return (None, if get { Class::Learned } else { Class::NoRoute });
    }
    if let Some(rest) = path.strip_prefix("/api/profile/learned/") {
        return match rest.strip_suffix("/remove") {
            Some(id) if word(id, usize::MAX) && *method == Method::POST => (None, Class::Learned),
            _ => (None, Class::NoRoute),
        };
    }
    let Some(rest) = path.strip_prefix("/api/bots/") else {
        return (None, Class::NoRoute);
    };
    let Some((bot, rest)) = rest.split_once("/memory") else {
        return (None, Class::NoRoute);
    };
    if !word(bot, usize::MAX) {
        return (None, Class::NoRoute);
    }
    let bot = Some(bot.to_owned());
    let reads_writes = matches!(*method, Method::GET | Method::PUT | Method::DELETE);
    let class = match rest {
        "" if get || *method == Method::PUT => Class::Inner,
        "/capacity" | "/journal" if get => Class::Inner,
        "/file" if reads_writes => Class::Inner,
        "/upkeep" if get => Class::Upkeep,
        "/tidy" | "/open" if *method == Method::POST => Class::Upkeep,
        "/mine" if get => Class::NoSuchBot,
        "/mine/file" => Class::NoSuchBot,
        "/team" => Class::NotFound,
        _ => {
            if let Some(thread) = rest.strip_prefix("/thread/")
                && word(thread, usize::MAX)
                && reads_writes
            {
                Class::InnerThread(thread.to_owned())
            } else if let Some(change) = rest
                .strip_prefix("/journal/")
                .and_then(|tail| tail.strip_suffix("/revert"))
                && word(change, usize::MAX)
                && *method == Method::POST
            {
                Class::Inner
            } else if rest.strip_prefix("/team/").is_some_and(|id| word(id, 64)) {
                Class::NotFound
            } else {
                Class::NoRoute
            }
        }
    };
    (bot, class)
}

/// Pinned Node's `requiredScope` and `companion/src/routes.ts` for the memory family.
fn rule(method: &Method, path: &str) -> (Scope, bool) {
    let (_, class) = classify(method, path);
    let client = match class {
        Class::NoSuchBot => true,
        Class::NotFound => {
            if path.ends_with("/team") {
                matches!(*method, Method::GET | Method::POST)
            } else {
                *method == Method::DELETE
            }
        }
        _ => false,
    };
    let companion = matches!(
        (
            method.as_str(),
            path.rsplit('/').next().unwrap_or_default(),
            &class
        ),
        ("GET", _, Class::Inner | Class::Upkeep)
            | ("PUT", "file", Class::Inner)
            | ("POST", "revert", Class::Inner)
            | (_, _, Class::Learned)
    );
    (if client { Scope::Client } else { Scope::Admin }, companion)
}

struct Front {
    inner: Router,
    memory: Arc<WorkspaceMemory>,
    upkeep: Arc<Upkeep>,
}

fn no_route(method: &Method, path: &str) -> Response {
    reply(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("no route: {method} {path}") }),
    )
}

fn reply(status: StatusCode, body: &Value) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body.to_string(),
    )
        .into_response()
}

/// The app's own window on this computer: the gate has checked a browser's request that names the desktop owner.
fn at_this_computer(request: &Request) -> bool {
    let headers = request.headers();
    request.extensions().get::<CompanionRead>().is_none()
        && !headers.contains_key("x-openmausbot-companion")
        && matches!(Caller::of(request.extensions()), Caller::Owner)
        && headers.contains_key("sec-fetch-site")
        && headers.contains_key("x-openmausbot-desktop-owner")
}

fn failed(failure: Failure) -> Response {
    match failure {
        Failure::Store(error) => reply(
            StatusCode::from_u16(error.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            &error.body(),
        ),
        Failure::Io(error) => reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": error.to_string() }),
        ),
    }
}

async fn blocking(work: impl FnOnce() -> Response + Send + 'static) -> Response {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// What bots learned into the server's one About me. A person who signs in with an address of their own may have an About
/// me of their own on Node, which this backend does not hold.
async fn learned_facts(front: &Front, request: Request) -> Response {
    if let Caller::Session(session) = Caller::of(request.extensions())
        && session.email.is_some()
    {
        return reply(
            StatusCode::NOT_IMPLEMENTED,
            &json!({ "error": "the About me of a person who signed in with their own address is not ported to the Rust backend, so this call was not answered" }),
        );
    }
    let memory = front.memory.clone();
    let id = request
        .uri()
        .path()
        .strip_prefix("/api/profile/learned/")
        .and_then(|rest| rest.strip_suffix("/remove"))
        .map(str::to_owned);
    blocking(move || {
        let Some(id) = id else {
            return reply(
                StatusCode::OK,
                &json!({ "learned": learned::list_learned(&memory.directory) }),
            );
        };
        let mut answer = None;
        let done = memory.with_about_me(&mut |held| {
            if learned::remove_learned(&memory.directory, held, &id)? {
                answer = Some(json!({
                    "ok": true,
                    "aboutMe": held.text(),
                    "learned": learned::list_learned(&memory.directory),
                }));
            }
            Ok(())
        });
        match (done, answer) {
            (Err(failure), _) => failed(failure),
            (Ok(()), Some(answer)) => reply(StatusCode::OK, &answer),
            (Ok(()), None) => reply(StatusCode::NOT_FOUND, &json!({ "error": ALREADY_REMOVED })),
        }
    })
    .await
}

/// `/memory/upkeep`, `/memory/tidy` and `/memory/open`.
async fn upkeep_routes(front: &Front, bot: String, request: Request) -> Response {
    let Some(stored) = front
        .memory
        .bot_exists(&bot)
        .then(|| front.memory.stored_bot(&bot))
    else {
        return reply(StatusCode::NOT_FOUND, &json!({ "error": "no such bot" }));
    };
    let Some(stored) = stored else {
        return reply(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({ "error": "The bot's settings could not be read" }),
        );
    };
    let here = at_this_computer(&request);
    let action = request
        .uri()
        .path()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_owned();
    let runs = front.upkeep.clone();
    match action.as_str() {
        "upkeep" => {
            blocking(move || {
                let mut body = serde_json::Map::new();
                body.insert("enabled".into(), json!(upkeep::enabled(&stored)));
                body.extend(runs.status(&bot));
                reply(StatusCode::OK, &Value::Object(body))
            })
            .await
        }
        "tidy" => {
            if !upkeep::enabled(&stored) {
                return reply(
                    StatusCode::CONFLICT,
                    &json!({ "error": "Switch on Memory upkeep for this bot first." }),
                );
            }
            blocking(move || {
                let now = jiff::Timestamp::now();
                let today = jiff::tz::TimeZone::system()
                    .to_datetime(now)
                    .strftime("%Y-%m-%d")
                    .to_string();
                match runs.tidy(&bot, &today, now.as_millisecond()) {
                    Ok(report) => reply(
                        StatusCode::OK,
                        &json!({ "report": report, "overview": overview_value(runs.journal(), &bot, here) }),
                    ),
                    Err(failure) => failed(failure),
                }
            })
            .await
        }
        _ => open_folder(front, &bot, request).await,
    }
}

async fn open_folder(front: &Front, bot: &str, request: Request) -> Response {
    let local = matches!(Caller::of(request.extensions()), Caller::Owner);
    let target = axum::body::to_bytes(request.into_body(), OPEN_BODY_MAX)
        .await
        .ok()
        .and_then(|bytes| omb_backend::json_input::from_slice::<Value>(&bytes).ok())
        .and_then(|body| match body["target"].as_str()? {
            "obsidian" => Some(Target::Obsidian),
            "folder" => Some(Target::Folder),
            _ => None,
        });
    let Some(target) = target else {
        return reply(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "target must be obsidian or folder" }),
        );
    };
    let folder = match front.memory.files.ensure_workspace(bot) {
        Ok(folder) => folder,
        Err(error) => return failed(error.into()),
    };
    let shown = folder.display().to_string();
    if !local {
        return reply(
            StatusCode::FORBIDDEN,
            &json!({
                "error": format!("This only works on the computer running OpenMausBot. The memory folder there is {shown}"),
                "workspacePath": shown,
            }),
        );
    }
    match upkeep::open_location(&folder, target).await {
        Ok(()) => reply(
            StatusCode::OK,
            &json!({ "ok": true, "workspacePath": shown }),
        ),
        Err(error) => reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": error, "workspacePath": shown }),
        ),
    }
}

async fn serve(State(front): State<Arc<Front>>, request: Request) -> Response {
    let (method, path) = (request.method().clone(), request.uri().path().to_owned());
    let (bot, class) = classify(&method, &path);
    match class {
        Class::NoRoute => no_route(&method, &path),
        Class::NotFound => reply(StatusCode::NOT_FOUND, &json!({ "error": "not found" })),
        Class::NoSuchBot => reply(StatusCode::NOT_FOUND, &json!({ "error": "no such bot" })),
        Class::Learned => learned_facts(&front, request).await,
        Class::Upkeep => upkeep_routes(&front, bot.unwrap_or_default(), request).await,
        Class::InnerThread(thread) => {
            let bot = bot.unwrap_or_default();
            if front.memory.bot_exists(&bot)
                && front.memory.owns_thread(&bot, &thread)
                && let Some(what) = front.memory.unported_for(&bot, &thread)
            {
                return reply(
                    StatusCode::NOT_IMPLEMENTED,
                    &json!({ "error": format!("{what} is not ported to the Rust backend, so this call was not answered") }),
                );
            }
            run_inner(&front, request).await
        }
        Class::Inner => run_inner(&front, request).await,
    }
}

async fn run_inner(front: &Front, mut request: Request) -> Response {
    if at_this_computer(&request) {
        request.extensions_mut().insert(OpensHere);
    }
    match front.inner.clone().oneshot(request).await {
        Ok(response) => response,
        Err(never) => match never {},
    }
}

/// The Memory panel's routes behind the workspace's gate.
pub(crate) fn memory_router(
    desktop: Arc<Desktop>,
    memory: Arc<WorkspaceMemory>,
    journal: Arc<MemoryJournal>,
) -> Router {
    let (exists, owns, scoped, titles) = (
        memory.clone(),
        memory.clone(),
        memory.clone(),
        memory.clone(),
    );
    let upkeep = Arc::new(Upkeep::new(journal.clone()));
    let inner = MemoryRoutes::new(journal, move |id| exists.bot_exists(id))
        .with_task_titles(move |bot, thread| titles.task_title(bot, thread))
        .with_thread_notes(
            move |bot, thread| owns.owns_thread(bot, thread),
            move |bot, thread| scoped.scoped(bot, thread),
        )
        .router();
    let front = Arc::new(Front {
        inner,
        memory,
        upkeep,
    });
    let rule: Rule = rule;
    Router::new()
        .route("/api/bots/{id}/memory", any(serve))
        .route("/api/bots/{id}/memory/{*rest}", any(serve))
        .route("/api/profile/learned", any(serve))
        .route("/api/profile/learned/{*rest}", any(serve))
        .with_state(front)
        .layer(axum::middleware::from_fn_with_state(
            Gate { desktop, rule },
            gate,
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(extra: Value) -> Value {
        let mut row = json!({ "role": "user", "kind": "text", "text": "x" });
        row.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        row
    }

    #[test]
    fn only_the_newest_ask_in_the_persons_own_words_may_change_about_me() {
        let answer = json!({ "role": "bot", "kind": "text", "text": "y" });
        let handed =
            json!({ "role": "bot", "kind": "text", "roomRequest": { "phase": "request" } });
        let mine = said(json!({}));
        assert_eq!(own_ask(&[mine.clone(), answer.clone()], false), Some(true));
        assert_eq!(
            own_ask(&[mine.clone(), handed, answer.clone()], false),
            Some(false)
        );
        for mark in [
            json!({ "sender": { "id": "p2" } }),
            json!({ "peerAsk": { "botId": "b2" } }),
            json!({ "via": "api" }),
        ] {
            assert_eq!(own_ask(&[mine.clone(), said(mark)], false), Some(false));
        }
        assert_eq!(own_ask(std::slice::from_ref(&answer), false), Some(false));
        assert_eq!(own_ask(&[answer], true), None);
    }

    #[test]
    fn phones_reach_what_the_companion_lets_through_and_no_more() {
        let phone = |method: Method, path: &str| rule(&method, path).1;
        assert!(phone(Method::GET, "/api/profile/learned"));
        assert!(phone(Method::POST, "/api/profile/learned/l1/remove"));
        assert!(phone(Method::GET, "/api/bots/b1/memory/upkeep"));
        assert!(phone(Method::PUT, "/api/bots/b1/memory/file"));
        assert!(!phone(Method::POST, "/api/bots/b1/memory/tidy"));
        assert!(!phone(Method::POST, "/api/bots/b1/memory/open"));
        assert!(!phone(Method::DELETE, "/api/bots/b1/memory/file"));
        assert!(!phone(Method::GET, "/api/bots/b1/memory/thread/t1"));
    }
}
