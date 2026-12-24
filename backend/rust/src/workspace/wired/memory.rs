use std::path::PathBuf;
use std::sync::{Arc, Weak};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use omb_backend::harness_mcp::{MemorySource, Refusal};
use omb_backend::memory::search::{MemoryIndex, recall};
use omb_backend::memory::{MemoryFiles, MemoryJournal, routes::MemoryRoutes};
use omb_backend::registry::{self, Part};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::gate::{Gate, Rule, Scope, gate};
use crate::desktop::Desktop;
use crate::workspace::{Workspace, history::Anchor};

const UNREADABLE: &str = "The conversation history could not be read, so no answer is given";
const SOURCE_NAME_MAX: usize = 60;
const RESTRICTED_ROOM: &str = "notes from a room with restricted audiences";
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

    pub(super) fn scoped(&self, bot_id: &str, thread: &str) -> bool {
        let in_room = self
            .lists(|_, groups| Self::room_of(groups, thread).is_some())
            .unwrap_or(true);
        if in_room || !self.owns_thread(bot_id, thread) {
            return false;
        }
        let routine = registry::read_part(&self.directory, Part::Bots)
            .ok()
            .and_then(|bots| {
                bots.as_array()?
                    .iter()
                    .find(|bot| bot["id"] == bot_id)?
                    .get("tasks")?
                    .as_array()?
                    .iter()
                    .find(|task| task["threadId"] == thread)
                    .map(|task| truthy(task.get("routineRunId")))
            })
            .unwrap_or(true);
        !routine && self.memory_home(bot_id).flatten().as_deref() != Some(thread)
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

    /// `!room && ownersOwnAsk(activePath)`: the last text a person wrote began this work, not a teammate or a bot.
    fn owners_own_ask(&self, bot_id: &str, thread_id: &str) -> bool {
        let Some(workspace) = self.workspace.upgrade() else {
            return true;
        };
        let in_room = self
            .lists(|_, groups| Self::room_of(groups, thread_id).is_some())
            .unwrap_or(true);
        if in_room || !self.owns_thread(bot_id, thread_id) {
            return false;
        }
        let Some(writes) = workspace.writes.get() else {
            return true;
        };
        let Ok(Some(page)) = writes.history.page(thread_id, 200, Anchor::Latest) else {
            return true;
        };
        let has_more = page.has_more;
        let branch = page.active_branch();
        match branch
            .iter()
            .rev()
            .find(|message| message["role"] == "user" && message["kind"] == "text")
        {
            Some(asked) => !truthy(asked.get("sender")) && !truthy(asked.get("peerAsk")),
            None => has_more || false,
        }
    }

    fn unported(&self, bot_id: &str, thread_id: &str) -> Option<&'static str> {
        self.unported_for(bot_id, thread_id)
    }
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
    fn owners_own_ask(&self, bot_id: &str, thread_id: &str) -> bool {
        self.0.owners_own_ask(bot_id, thread_id)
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
    );
    (if client { Scope::Client } else { Scope::Admin }, companion)
}

struct Front {
    inner: Router,
    memory: Arc<WorkspaceMemory>,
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

async fn serve(State(front): State<Arc<Front>>, request: Request) -> Response {
    let (method, path) = (request.method().clone(), request.uri().path().to_owned());
    let (bot, class) = classify(&method, &path);
    match class {
        Class::NoRoute => no_route(&method, &path),
        Class::NotFound => reply(StatusCode::NOT_FOUND, &json!({ "error": "not found" })),
        Class::NoSuchBot => reply(StatusCode::NOT_FOUND, &json!({ "error": "no such bot" })),
        Class::Learned => reply(
            StatusCode::NOT_IMPLEMENTED,
            &json!({ "error": "the facts the person's About me learned are not ported to the Rust backend, so this call was not answered" }),
        ),
        Class::Upkeep => {
            let bot = bot.unwrap_or_default();
            if !front.memory.bot_exists(&bot) {
                return reply(StatusCode::NOT_FOUND, &json!({ "error": "no such bot" }));
            }
            reply(
                StatusCode::NOT_IMPLEMENTED,
                &json!({ "error": "memory upkeep, tidying and opening the memory folder are not ported to the Rust backend, so this call was not answered" }),
            )
        }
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

async fn run_inner(front: &Front, request: Request) -> Response {
    match front.inner.clone().oneshot(request).await {
        Ok(response) => response,
        Err(never) => match never {},
    }
}

/// The Memory panel's routes behind the workspace's gate.
pub(crate) fn memory_router(
    desktop: Arc<Desktop>,
    memory: Arc<WorkspaceMemory>,
    files: Arc<MemoryFiles>,
) -> Router {
    let (exists, owns, scoped, titles) = (
        memory.clone(),
        memory.clone(),
        memory.clone(),
        memory.clone(),
    );
    let inner = MemoryRoutes::new(Arc::new(MemoryJournal::new(files)), move |id| {
        exists.bot_exists(id)
    })
    .with_task_titles(move |bot, thread| titles.task_title(bot, thread))
    .with_thread_notes(
        move |bot, thread| owns.owns_thread(bot, thread),
        move |bot, thread| scoped.scoped(bot, thread),
    )
    .router();
    let front = Arc::new(Front { inner, memory });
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
