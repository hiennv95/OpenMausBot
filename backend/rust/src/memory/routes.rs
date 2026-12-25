//! The Memory panel's routes, from pinned Node's `server/routes/bot-memory.ts`: the overview, one file, a conversation's
//! notes, the journal and Undo.
//!
//! Security: these routes check no session; mount them behind the workspace's gate. Not served: the Cloud lending review,
//! a Team Cloud member's own layer. Upkeep, opening the folder and learned About-me facts are the server's own (`super::upkeep`, `super::learned`).

use std::sync::{Arc, LazyLock};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use regex::Regex;
use serde_json::{Map, Value, json};

use super::journal::{By, MemoryJournal};
use super::store::{Failure, MEMORY_INDEX, capacity, is_thread_notes, thread_notes_path};

const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

type BotExists = Box<dyn Fn(&str) -> bool + Send + Sync>;
type TaskTitle = Box<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;
type ThreadCheck = Box<dyn Fn(&str, &str) -> bool + Send + Sync>;

/// On a request from the app's own window on this computer, which may open the memory folder.
#[derive(Clone, Copy)]
pub struct OpensHere;

fn opens_here(request: &Request) -> bool {
    request.extensions().get::<OpensHere>().is_some()
}

pub struct MemoryRoutes {
    journal: Arc<MemoryJournal>,
    bot_exists: BotExists,
    task_title: TaskTitle,
    owns_thread: ThreadCheck,
    scoped_thread: ThreadCheck,
}

impl MemoryRoutes {
    pub fn new(
        journal: Arc<MemoryJournal>,
        bot_exists: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            journal,
            bot_exists: Box::new(bot_exists),
            task_title: Box::new(|_, _| None),
            owns_thread: Box::new(|_, _| false),
            scoped_thread: Box::new(|_, _| false),
        }
    }

    /// The title a journal row shows for the conversation that made it.
    pub fn with_task_titles(
        mut self,
        title: impl Fn(&str, &str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        self.task_title = Box::new(title);
        self
    }

    /// `owns`: the conversation is one of this bot's; `scoped`: its saves default to its own notes.
    pub fn with_thread_notes(
        mut self,
        owns: impl Fn(&str, &str) -> bool + Send + Sync + 'static,
        scoped: impl Fn(&str, &str) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.owns_thread = Box::new(owns);
        self.scoped_thread = Box::new(scoped);
        self
    }

    pub fn router(self) -> Router {
        Router::new()
            .route("/api/bots/{id}/memory", any(answer))
            .route("/api/bots/{id}/memory/{*rest}", any(answer))
            .with_state(Arc::new(self))
    }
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

fn status(code: u16) -> StatusCode {
    StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

fn bad(message: &str) -> Response {
    reply(StatusCode::BAD_REQUEST, &json!({ "error": message }))
}

fn not_found(message: &str) -> Response {
    reply(StatusCode::NOT_FOUND, &json!({ "error": message }))
}

fn failure(error: Failure) -> Response {
    match error {
        Failure::Store(error) => reply(status(error.status), &error.body()),
        Failure::Io(error) => reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": error.to_string() }),
        ),
    }
}

async fn body_json(body: Body) -> Option<Value> {
    let bytes = to_bytes(body, MAX_BODY_BYTES).await.ok()?;
    if bytes.is_empty() {
        return Some(Value::Null);
    }
    crate::json_input::from_slice(&bytes).ok()
}

fn optional_text(object: &Map<String, Value>, key: &str) -> Result<Option<String>, ()> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(()),
    }
}

fn query_value(request: &Request, key: &str) -> Option<String> {
    let query = request.uri().query()?;
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
}

async fn answer(State(routes): State<Arc<MemoryRoutes>>, request: Request) -> Response {
    static ROUTE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^/api/bots/([\w-]+)/memory(?:/(.*))?$").expect("memory route")
    });
    let path = request.uri().path().to_owned();
    let Some(matched) = ROUTE.captures(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let bot = matched[1].to_owned();
    let rest = matched.get(2).map_or("", |rest| rest.as_str()).to_owned();
    let method = request.method().clone();
    let here = opens_here(&request);
    let journal = routes.journal.clone();
    let blocking = |work: Box<dyn FnOnce() -> Response + Send>| async move {
        tokio::task::spawn_blocking(work)
            .await
            .unwrap_or_else(|error| {
                reply(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": error.to_string() }),
                )
            })
    };
    let segments: Vec<&str> = rest.split('/').collect();
    match (method.clone(), segments.as_slice()) {
        (Method::GET, [""]) => {
            if !(routes.bot_exists)(&bot) {
                return not_found("no such bot");
            }
            blocking(Box::new(move || overview_with_index(&journal, &bot, here))).await
        }
        (Method::PUT, [""]) => {
            if !(routes.bot_exists)(&bot) {
                return not_found("no such bot");
            }
            let body = body_json(request.into_body()).await;
            let Some(text) = body
                .as_ref()
                .and_then(|body| body.get("text"))
                .and_then(Value::as_str)
                .map(str::to_owned)
            else {
                return bad("text must be a string");
            };
            blocking(Box::new(move || {
                let by = By {
                    actor: "person",
                    via: "api",
                    thread_id: None,
                };
                match journal.write(&bot, MEMORY_INDEX, &text, &by, None) {
                    Ok((doc, _)) => reply(
                        StatusCode::OK,
                        &json!({ "ok": true, "hash": doc.hash, "truncated": capacity(&doc.text)["truncated"] }),
                    ),
                    Err(Failure::Store(error)) if error.code == "too-large" => bad(&error.message),
                    Err(error) => failure(error),
                }
            }))
            .await
        }
        (Method::GET, ["capacity"]) => {
            if !(routes.bot_exists)(&bot) {
                return not_found("no such bot");
            }
            blocking(Box::new(move || match journal.files().overview(&bot) {
                Ok(overview) => {
                    let mut index = overview["index"].as_object().cloned().unwrap_or_default();
                    index.shift_remove("hash");
                    reply(StatusCode::OK, &json!({ "index": index }))
                }
                Err(error) => failure(error),
            }))
            .await
        }
        (Method::GET | Method::PUT | Method::DELETE, ["file"]) => {
            if !(routes.bot_exists)(&bot) {
                return not_found("no such bot");
            }
            serve_file(&routes, bot, method, request).await
        }
        (Method::GET | Method::PUT | Method::DELETE, ["thread", thread]) if is_word_id(thread) => {
            let thread = (*thread).to_owned();
            if !(routes.bot_exists)(&bot) || !(routes.owns_thread)(&bot, &thread) {
                return not_found("no such conversation");
            }
            let scoped = (routes.scoped_thread)(&bot, &thread);
            serve_thread_notes(journal, bot, thread, scoped, method, request).await
        }
        (Method::GET, ["journal"]) => {
            if !(routes.bot_exists)(&bot) {
                return not_found("no such bot");
            }
            let limit = query_value(&request, "limit")
                .map_or(50.0, |text| js_number(&text))
                .clamp(1.0, 200.0);
            let rows: Vec<Value> = journal
                .read(&bot, limit)
                .into_iter()
                .map(|row| for_client(&routes, &bot, row))
                .collect();
            reply(StatusCode::OK, &json!({ "entries": rows }))
        }
        (Method::POST, ["journal", change, "revert"]) if is_word_id(change) => {
            if !(routes.bot_exists)(&bot) {
                return not_found("no such bot");
            }
            let change = (*change).to_owned();
            let routes = routes.clone();
            blocking(Box::new(move || {
                match routes.journal.revert(&bot, &change, None) {
                    Ok(Ok((entry, doc))) => {
                        let mut body = Map::new();
                        body.insert("ok".into(), json!(true));
                        body.extend(doc.fields());
                        body.insert(
                            "entry".into(),
                            entry.map_or(Value::Null, |entry| for_client(&routes, &bot, entry)),
                        );
                        body.insert(
                            "overview".into(),
                            overview_value(&routes.journal, &bot, here),
                        );
                        reply(StatusCode::OK, &Value::Object(body))
                    }
                    Ok(Err(refusal)) => reply(status(refusal.status), &refusal.body),
                    Err(error) => failure(error),
                }
            }))
            .await
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

fn is_word_id(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// `Number(text) || 50` for the journal's limit.
fn js_number(text: &str) -> f64 {
    let trimmed = text.trim();
    let number = if trimmed.is_empty() {
        0.0
    } else {
        trimmed.parse::<f64>().unwrap_or(f64::NAN)
    };
    if number == 0.0 || number.is_nan() {
        50.0
    } else {
        number
    }
}

/// `journalEntryForClient`: without the text it replaced, with the conversation's title.
fn for_client(routes: &MemoryRoutes, bot: &str, mut entry: Value) -> Value {
    if let Some(fields) = entry.as_object_mut() {
        fields.shift_remove("before");
        let title = fields
            .get("threadId")
            .and_then(Value::as_str)
            .and_then(|thread| (routes.task_title)(bot, thread))
            .filter(|title| !title.is_empty());
        if let Some(title) = title {
            fields.insert("threadTitle".into(), json!(title));
        }
    }
    entry
}

/// `overviewFor`: the overview and whether this caller may open the folder on this computer.
pub fn overview_value(journal: &MemoryJournal, bot: &str, here: bool) -> Value {
    match journal.files().overview(bot) {
        Ok(mut overview) => {
            overview.insert("canOpenHere".into(), json!(here));
            Value::Object(overview)
        }
        Err(_) => Value::Null,
    }
}

fn overview_with_index(journal: &MemoryJournal, bot: &str, here: bool) -> Response {
    let files = journal.files();
    let overview = match files.overview(bot) {
        Ok(overview) => overview,
        Err(error) => return failure(error),
    };
    let text = match files.read_doc(bot, MEMORY_INDEX) {
        Ok(doc) => doc.text,
        Err(error) => return failure(error),
    };
    let truncated = overview["index"]["truncated"].clone();
    let mut body = overview;
    body.insert("canOpenHere".into(), json!(here));
    body.insert("text".into(), json!(text));
    body.insert("truncated".into(), truncated);
    reply(StatusCode::OK, &Value::Object(body))
}

const THREAD_NOTES_ELSEWHERE: &str = "a conversation's notes are at /memory/thread/<thread id>";

fn thread_notes_refusal() -> Response {
    reply(
        StatusCode::BAD_REQUEST,
        &json!({ "error": THREAD_NOTES_ELSEWHERE, "code": "path" }),
    )
}

async fn serve_file(
    routes: &Arc<MemoryRoutes>,
    bot: String,
    method: Method,
    request: Request,
) -> Response {
    let here = opens_here(&request);
    let asked = query_value(&request, "path");
    if is_thread_notes(asked.as_deref().unwrap_or("")) {
        return thread_notes_refusal();
    }
    let routes = routes.clone();
    if method == Method::GET {
        let path = asked.unwrap_or_else(|| MEMORY_INDEX.to_owned());
        return tokio::task::spawn_blocking(move || {
            match routes.journal.files().read_doc(&bot, &path) {
                Ok(doc) => reply(StatusCode::OK, &Value::Object(doc.fields())),
                Err(error) => failure(error),
            }
        })
        .await
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    if method == Method::PUT {
        let body = body_json(request.into_body()).await;
        let parsed = body.as_ref().and_then(Value::as_object).and_then(|object| {
            let text = object.get("text")?.as_str()?.to_owned();
            let path = optional_text(object, "path").ok()?;
            let expected = optional_text(object, "expectedHash").ok()?;
            Some((
                path.unwrap_or_else(|| MEMORY_INDEX.to_owned()),
                text,
                expected,
            ))
        });
        let Some((path, text, expected)) = parsed else {
            return bad("text must be a string; path and expectedHash are optional strings");
        };
        if is_thread_notes(&path) {
            return thread_notes_refusal();
        }
        return tokio::task::spawn_blocking(move || {
            let by = By {
                actor: "person",
                via: "ui",
                thread_id: None,
            };
            match routes
                .journal
                .write(&bot, &path, &text, &by, expected.as_deref())
            {
                Ok((doc, entry)) => {
                    let mut body = Map::new();
                    body.insert("ok".into(), json!(true));
                    body.extend(doc.fields());
                    body.insert(
                        "entry".into(),
                        entry.map_or(Value::Null, |entry| for_client(&routes, &bot, entry)),
                    );
                    body.insert(
                        "overview".into(),
                        overview_value(&routes.journal, &bot, here),
                    );
                    reply(StatusCode::OK, &Value::Object(body))
                }
                Err(error) => failure(error),
            }
        })
        .await
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    let path = asked.unwrap_or_default();
    tokio::task::spawn_blocking(move || {
        let by = By {
            actor: "person",
            via: "ui",
            thread_id: None,
        };
        match routes.journal.delete(&bot, &path, &by) {
            Ok(entry) => {
                let body = json!({
                    "ok": true, "path": path,
                    "entry": entry.map_or(Value::Null, |entry| for_client(&routes, &bot, entry)),
                    "overview": overview_value(&routes.journal, &bot, here),
                });
                reply(StatusCode::OK, &body)
            }
            Err(error) => failure(error),
        }
    })
    .await
    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// A conversation's notes are kept out of the journal, which outlives a deleted conversation and travels in a move.
async fn serve_thread_notes(
    journal: Arc<MemoryJournal>,
    bot: String,
    thread: String,
    scoped: bool,
    method: Method,
    request: Request,
) -> Response {
    let notes = thread_notes_path(&thread);
    let with_scope = move |doc: super::store::Doc, ok: bool| {
        let mut body = Map::new();
        if ok {
            body.insert("ok".into(), json!(true));
        }
        body.extend(doc.fields());
        body.insert("scoped".into(), json!(scoped));
        reply(StatusCode::OK, &Value::Object(body))
    };
    let parsed = if method == Method::PUT {
        let body = body_json(request.into_body()).await;
        let parsed = body.as_ref().and_then(Value::as_object).and_then(|object| {
            let text = object.get("text")?.as_str()?.to_owned();
            let expected = optional_text(object, "expectedHash").ok()?;
            Some((text, expected))
        });
        match parsed {
            Some(parsed) => Some(parsed),
            None => return bad("text must be a string; expectedHash is an optional string"),
        }
    } else {
        None
    };
    tokio::task::spawn_blocking(move || {
        let files = journal.files();
        let done = (|| -> Result<Response, Failure> {
            match (method, parsed) {
                (Method::GET, _) => Ok(with_scope(files.read_doc(&bot, &notes)?, false)),
                (Method::DELETE, _) => {
                    files.delete_doc(&bot, &notes)?;
                    Ok(with_scope(files.read_doc(&bot, &notes)?, false))
                }
                (_, Some((text, expected))) => {
                    files.write_doc(&bot, &notes, &text, expected.as_deref())?;
                    Ok(with_scope(files.read_doc(&bot, &notes)?, true))
                }
                _ => Ok(StatusCode::NOT_FOUND.into_response()),
            }
        })();
        done.unwrap_or_else(failure)
    })
    .await
    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}
