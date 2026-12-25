use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Path, Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use omb_backend::data::js_len;
use omb_backend::harness_mcp::{BurgerSource, Capability};
use omb_backend::skill_burger::executors::{Answer, Executors, InternalRoutes};
use omb_backend::skill_burger::runner::{StepExecutors, Stop};
use omb_backend::skill_burger::runs::{BurgerTurn, SkillBurgerRuns};
use omb_backend::skill_burger::store::{
    NotSaved, Refused, Save, find_workflow_skill, list_workflow_skills, read_workflow_skill,
    remove_workflow_skill, rename_workflow_skill, replace_workflow_skill, save_workflow_skill,
    saver_of,
};
use omb_backend::template_privacy::redact_credentials;
use serde_json::{Map, Value, json};

use super::card_answer::Caller;
use super::gate::{Gate, Rule, Scope, gate};
use super::skills::WorkspaceSkills;
use crate::desktop::Desktop;
use crate::workspace::{Workspace, history::Anchor};

const NOT_YOURS: &str = "Only the person who saved this Skill Burger, or an admin, can change it.";
const FROM_A_RUN: &str = "saving a Skill Burger from a finished run";
const BODY_MAX: usize = 1024 * 1024;
/// How far back a step's row is looked for when the run was paused by an earlier turn.
const ROWS_BACK: usize = 500;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
}

/// Saved Skill Burgers on this workspace: their runs from a bot's turn and the app's list of them, over one Undo store.
pub(crate) struct WorkspaceBurgers {
    runs: SkillBurgerRuns,
    skills: WorkspaceSkills,
}

impl WorkspaceBurgers {
    pub(crate) fn new(skills: WorkspaceSkills) -> Self {
        Self {
            runs: SkillBurgerRuns::new(skills.directory.clone(), now_ms),
            skills,
        }
    }

    /// `store.taskByThread(bot, thread)?.cwd || store.bot(bot)?.cwd || workspaceDir(bot)`.
    fn folder(&self, bot_id: &str, thread_id: &str) -> PathBuf {
        let bot = self.skills.raw_bot(bot_id).unwrap_or_default();
        let set = |cwd: &Value| {
            cwd.as_str()
                .filter(|cwd| !cwd.is_empty())
                .map(PathBuf::from)
        };
        bot["tasks"]
            .as_array()
            .and_then(|tasks| tasks.iter().find(|task| task["threadId"] == thread_id))
            .and_then(|task| set(&task["cwd"]))
            .or_else(|| set(&bot["cwd"]))
            .unwrap_or_else(|| self.skills.directory.join("workspaces").join(bot_id))
    }
}

#[derive(Clone)]
pub(crate) struct SharedBurgers(pub(crate) Arc<WorkspaceBurgers>);

impl BurgerSource for SharedBurgers {
    fn runs(&self) -> &SkillBurgerRuns {
        &self.0.runs
    }

    fn turn(&self, capability: &Capability) -> Arc<dyn BurgerTurn> {
        let (bot, thread) = (&capability.bot_id, &capability.thread_id);
        let turn_id = self.0.skills.workspace.upgrade().and_then(|workspace| {
            workspace
                .coordinator
                .turn_id(thread, &capability.generation)
        });
        let (driver, instance) = self
            .0
            .skills
            .engine_in(bot, thread)
            .unwrap_or_else(|| ("claudeAgent".to_owned(), String::new()));
        Arc::new(CallingTurn {
            bot_id: bot.clone(),
            thread_id: thread.clone(),
            turn_id,
            driver,
            instance,
            folder: self.0.folder(bot, thread),
            skills: self.0.skills.clone(),
            rows: Mutex::default(),
        })
    }
}

/// The doors of a step that opens a page. This server mounts neither a bot's own browser nor a cloud computer in a turn, and
/// says so as pinned Node does for a bot that has none.
struct NoDoors;

impl InternalRoutes for NoDoors {
    fn call(&self, kind: &str, _path: &str, _body: Option<&Value>, _stop: &Stop) -> Answer {
        let body = if kind == "browser" {
            json!({ "error": "this bot's browser isn't available" })
        } else {
            json!({})
        };
        Answer {
            ok: false,
            body,
            status: None,
        }
    }
}

struct CallingTurn {
    bot_id: String,
    thread_id: String,
    turn_id: Option<String>,
    driver: String,
    instance: String,
    folder: PathBuf,
    skills: WorkspaceSkills,
    /// The stored row of each step this call showed.
    rows: Mutex<HashMap<String, Value>>,
}

impl CallingTurn {
    fn runtime(&self, workspace: &Workspace, mut event: Value) {
        event["eventId"] = json!(uuid::Uuid::new_v4().to_string());
        event["createdAt"] = json!(omb_backend::skills::learned::iso_now());
        event["provider"] = json!(self.driver);
        event["providerInstanceId"] = json!(self.instance);
        event["threadId"] = json!(self.thread_id);
        event["itemType"] = json!("tool");
        if let Some(turn) = &self.turn_id {
            event["turnId"] = json!(turn);
        }
        let mut state = workspace.state.lock().expect("workspace lock");
        workspace.publish_frame(&mut state, "runtime", json!({ "event": event }));
    }

    fn show(&self, workspace: &Workspace, kind: &str, row: &Value) {
        super::skill_tools::publish_row(workspace, &self.thread_id, kind, row);
    }

    fn started(&self, workspace: &Workspace, event: &Value) -> std::io::Result<()> {
        let item = event["itemId"].as_str().unwrap_or_default();
        let title = event["title"].as_str().unwrap_or("tool");
        let mut tool = json!({ "name": redact_credentials(title, &[]) });
        if let Some(input) = event["input"].as_str() {
            tool["input"] = json!(redact_credentials(input, &[]));
        }
        tool["itemId"] = json!(item);
        let mut row = json!({ "kind": "activity", "tool": tool });
        if let Some(turn) = &self.turn_id {
            row["turnId"] = json!(turn);
        }
        let Some(writes) = workspace.writes.get() else {
            return Ok(());
        };
        let held = writes.writable.lease.blocking_lock();
        let row = writes
            .writable
            .messages
            .append_activity(&held, &self.thread_id, row)?;
        self.rows
            .lock()
            .expect("burger rows")
            .insert(item.to_owned(), row.clone());
        self.show(workspace, "message", &row);
        Ok(())
    }

    fn row(&self, item: &str) -> Option<Value> {
        self.rows.lock().expect("burger rows").get(item).cloned()
    }

    fn completed(&self, workspace: &Workspace, event: &Value) -> std::io::Result<()> {
        let item = event["itemId"].as_str().unwrap_or_default();
        let Some(writes) = workspace.writes.get() else {
            return Ok(());
        };
        let row = match self.row(item) {
            Some(row) => row,
            // The step was shown by the call that paused the run.
            None => {
                let found = writes
                    .history
                    .page(&self.thread_id, ROWS_BACK, Anchor::Latest)?
                    .and_then(|page| {
                        page.active_branch()
                            .iter()
                            .rev()
                            .find(|row| row["tool"]["itemId"] == item)
                            .map(|row| json!({ "id": row["id"], "tool": row["tool"] }))
                    });
                match found {
                    Some(row) => row,
                    None => return Ok(()),
                }
            }
        };
        let mut tool = row["tool"].clone();
        tool["ok"] = json!(event["ok"] != false);
        if let Some(output) = event["output"].as_str() {
            tool["output"] = json!(redact_credentials(output, &[]));
        }
        let held = writes.writable.lease.blocking_lock();
        let patched = writes.writable.messages.patch_row(
            &held,
            &self.thread_id,
            row["id"].as_str().unwrap_or_default(),
            json!({ "tool": tool }),
        )?;
        if let Some(row) = patched {
            self.show(workspace, "message.patch", &row);
        }
        Ok(())
    }
}

impl BurgerTurn for CallingTurn {
    fn bot_id(&self) -> String {
        self.bot_id.clone()
    }

    fn thread_id(&self) -> String {
        self.thread_id.clone()
    }

    fn executors(&self) -> Arc<dyn StepExecutors> {
        Arc::new(Executors {
            bot_id: self.bot_id.clone(),
            cwd: self.folder.clone(),
            internal: Arc::new(NoDoors),
        })
    }

    fn publish(&self, event: Value) {
        let Some(workspace) = self.skills.workspace.upgrade() else {
            return;
        };
        let mut shown = event.clone();
        for key in ["title", "input", "output"] {
            if let Some(text) = shown[key].as_str() {
                shown[key] = json!(redact_credentials(text, &[]));
            }
        }
        self.runtime(&workspace, shown);
        let stored = if event["type"] == "item.started" {
            self.started(&workspace, &event)
        } else {
            self.completed(&workspace, &event)
        };
        // A run goes on when its row could not be written, as pinned Node's bus does.
        if let Err(error) = stored {
            eprintln!("[skill-burgers] could not show a step in the conversation: {error}");
        }
    }

    fn may_edit_burgers(&self) -> bool {
        std::env::var("OMB_CLOUD_ROLE").as_deref() != Ok("team")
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

fn error(status: StatusCode, words: &str) -> Response {
    reply(status, &json!({ "error": words }))
}

fn unported(what: &str) -> Response {
    error(
        StatusCode::NOT_IMPLEMENTED,
        &format!("{what} is not ported to the Rust backend, so this call was not answered"),
    )
}

fn stale() -> Response {
    error(
        StatusCode::CONFLICT,
        "This Skill Burger changed since. Reload and try again.",
    )
}

fn refused(refused: Refused, failed: StatusCode) -> Response {
    match refused {
        Refused::Stale => stale(),
        Refused::Error(why) => error(failed, &why),
    }
}

fn not_saved(why: NotSaved) -> Response {
    match why {
        NotSaved::Stale => stale(),
        NotSaved::Taken => error(StatusCode::CONFLICT, "That name is taken. Try another."),
        NotSaved::Error(why) => error(StatusCode::UNPROCESSABLE_ENTITY, &why),
    }
}

fn admin(caller: &Caller) -> bool {
    match caller {
        Caller::Owner => true,
        Caller::Session(session) => session.admin,
    }
}

/// Only whoever saved a burger, or an admin, renames it, removes it or changes its steps.
fn may_change(burgers: &WorkspaceBurgers, caller: &Caller, name: &str) -> bool {
    match caller {
        Caller::Owner => true,
        Caller::Session(session) => {
            session.admin
                || (!session.person.is_empty()
                    && saver_of(burgers.runs.library(), name)
                        .is_some_and(|saver| saver == session.person))
        }
    }
}

fn only(body: &Map<String, Value>, keys: &[&str]) -> bool {
    body.keys().all(|key| keys.contains(&key.as_str()))
}

fn text<'a>(
    body: &'a Map<String, Value>,
    key: &str,
    (min, max): (usize, usize),
) -> Option<&'a str> {
    body.get(key)
        .and_then(Value::as_str)
        .filter(|text| (min..=max).contains(&js_len(text)))
}

struct Asked {
    method: Method,
    name: Option<String>,
    runner: Option<String>,
    sha256: Option<String>,
    body: Value,
}

fn list(burgers: &WorkspaceBurgers, caller: &Caller) -> Response {
    let skills: Vec<Value> = list_workflow_skills(burgers.runs.library())
        .into_iter()
        .map(|mut skill| {
            let name = skill["name"].as_str().unwrap_or_default().to_owned();
            skill["canChange"] = json!(may_change(burgers, caller, &name));
            skill
        })
        .collect();
    reply(StatusCode::OK, &json!({ "skills": skills }))
}

/// `POST /api/skill-burgers` with a workflow: the Undo of a removal, put back where it was under its name.
fn restore(burgers: &WorkspaceBurgers, caller: &Caller, body: &Value) -> Response {
    let wrong = || error(StatusCode::BAD_REQUEST, "Send botId and threadId.");
    let Some(body) = body.as_object() else {
        return wrong();
    };
    let Some(workflow) = body.get("workflow") else {
        let from_a_run = text(body, "botId", (1, 100)).is_some()
            && text(body, "threadId", (1, 200)).is_some()
            && only(
                body,
                &["botId", "threadId", "summary", "name", "skip", "inputs"],
            );
        return if from_a_run {
            unported(FROM_A_RUN)
        } else {
            wrong()
        };
    };
    let origin = text(body, "botId", (1, 100));
    let (Some(name), true) = (
        text(body, "name", (0, 64)),
        only(body, &["workflow", "name", "botId"])
            && (origin.is_some() || !body.contains_key("botId")),
    ) else {
        return wrong();
    };
    // Which members may chat with a bot is a Team Cloud's own list, which this server does not keep: an admin alone.
    if !admin(caller) {
        return error(StatusCode::FORBIDDEN, NOT_YOURS);
    }
    let saved = save_workflow_skill(
        burgers.runs.library(),
        burgers.runs.own(),
        &bot_ids(burgers),
        &Save {
            workflow,
            name: Some(name),
            origin,
            saved_by: match caller {
                Caller::Owner => None,
                Caller::Session(session) => Some(&session.person),
            },
        },
    );
    match saved {
        Ok(skill) => reply(StatusCode::CREATED, &json!({ "skill": skill })),
        Err(why) => not_saved(why),
    }
}

fn bot_ids(burgers: &WorkspaceBurgers) -> Vec<String> {
    burgers
        .skills
        .roster()
        .iter()
        .filter_map(|bot| bot["id"].as_str().map(str::to_owned))
        .collect()
}

fn change(burgers: &WorkspaceBurgers, caller: &Caller, name: &str, body: &Value) -> Response {
    let library = burgers.runs.library();
    let empty = Map::new();
    let body = body.as_object().unwrap_or(&empty);
    let to = text(body, "rename", (1, 64)).filter(|_| {
        only(body, &["rename", "sha256"])
            && (!body.contains_key("sha256") || text(body, "sha256", (0, 64)).is_some())
    });
    let undo = text(body, "undo", (1, 64)).filter(|_| only(body, &["undo"]));
    if to.is_none() && undo.is_none() {
        return error(StatusCode::BAD_REQUEST, "Send rename or undo.");
    }
    if !may_change(burgers, caller, name) {
        return error(StatusCode::FORBIDDEN, NOT_YOURS);
    }
    if let Some(to) = to {
        let renamed = rename_workflow_skill(
            library,
            burgers.runs.own(),
            &bot_ids(burgers),
            (name, to),
            text(body, "sha256", (0, 64)),
        );
        return match renamed {
            Ok(skill) => reply(StatusCode::OK, &json!({ "skill": skill })),
            Err(why) => not_saved(why),
        };
    }
    let kept = undo
        .and_then(|undo| burgers.runs.edits().take(undo))
        .filter(|kept| kept.name == name);
    let Some(kept) = kept else {
        return error(StatusCode::NOT_FOUND, "There is nothing to undo.");
    };
    match replace_workflow_skill(library, name, &kept.previous, &kept.sha256) {
        Ok(skill) => reply(StatusCode::OK, &json!({ "skill": skill })),
        Err(why) => refused(why, StatusCode::UNPROCESSABLE_ENTITY),
    }
}

fn read(burgers: &WorkspaceBurgers, caller: &Caller, name: &str, runner: Option<&str>) -> Response {
    let library = burgers.runs.library();
    let found = match runner.filter(|runner| !runner.is_empty()) {
        Some(_) if !admin(caller) => None,
        Some(runner) => find_workflow_skill(burgers.runs.own(), library, runner, name)
            .map(|found| json!({ "workflow": found.workflow })),
        None => read_workflow_skill(library, name),
    };
    match found {
        Some(found) => reply(StatusCode::OK, &found),
        None => error(StatusCode::NOT_FOUND, "No such skill."),
    }
}

fn answer(burgers: &WorkspaceBurgers, caller: &Caller, asked: &Asked) -> Response {
    let Some(name) = asked.name.as_deref() else {
        return match asked.method {
            Method::GET => list(burgers, caller),
            Method::POST => restore(burgers, caller, &asked.body),
            _ => error(StatusCode::METHOD_NOT_ALLOWED, "Use GET or POST."),
        };
    };
    match asked.method {
        Method::GET => read(burgers, caller, name, asked.runner.as_deref()),
        Method::PATCH => change(burgers, caller, name, &asked.body),
        Method::DELETE if !may_change(burgers, caller, name) => {
            error(StatusCode::FORBIDDEN, NOT_YOURS)
        }
        Method::DELETE => {
            match remove_workflow_skill(burgers.runs.library(), name, asked.sha256.as_deref()) {
                Ok(()) => reply(StatusCode::OK, &json!({ "removed": true })),
                Err(why) => refused(why, StatusCode::INTERNAL_SERVER_ERROR),
            }
        }
        _ => error(StatusCode::METHOD_NOT_ALLOWED, "Use GET, PATCH or DELETE."),
    }
}

fn query(request: &Request, key: &str) -> Option<String> {
    url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
}

async fn serve(burgers: Arc<WorkspaceBurgers>, name: Option<String>, request: Request) -> Response {
    let caller = Caller::of(request.extensions());
    let (runner, sha256) = (query(&request, "runner"), query(&request, "sha256"));
    let method = request.method().clone();
    let body = if matches!(method, Method::POST | Method::PATCH) {
        let Ok(bytes) = axum::body::to_bytes(request.into_body(), BODY_MAX).await else {
            return error(StatusCode::PAYLOAD_TOO_LARGE, "body too large");
        };
        if bytes.is_empty() {
            json!({})
        } else {
            match omb_backend::json_input::from_slice::<Value>(&bytes) {
                Ok(body) => body,
                Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON body"),
            }
        }
    } else {
        Value::Null
    };
    let asked = Asked {
        method,
        name,
        runner,
        sha256,
        body,
    };
    tokio::task::spawn_blocking(move || answer(&burgers, &caller, &asked))
        .await
        .unwrap_or_else(|_| {
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the Skill Burger could not be read",
            )
        })
}

async fn all(State(burgers): State<Arc<WorkspaceBurgers>>, request: Request) -> Response {
    serve(burgers, None, request).await
}

async fn one(
    State(burgers): State<Arc<WorkspaceBurgers>>,
    Path(name): Path<String>,
    request: Request,
) -> Response {
    serve(burgers, Some(name), request).await
}

/// `GET .../{name}/runs`: a burger's recent runs.
async fn runs(
    State(burgers): State<Arc<WorkspaceBurgers>>,
    Path(name): Path<String>,
    request: Request,
) -> Response {
    if request.method() != Method::GET {
        return error(StatusCode::METHOD_NOT_ALLOWED, "Use GET, PATCH or DELETE.");
    }
    tokio::task::spawn_blocking(move || {
        let bots = bot_ids(&burgers);
        let runs = burgers.runs.history().list(&name, Some(&bots));
        reply(StatusCode::OK, &json!({ "runs": runs }))
    })
    .await
    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// The routes that read a finished run's own steps: the draft on its card, its one-line summary, and a fix or a new case
/// added from what the bot did.
async fn from_a_run(request: Request) -> Response {
    if request.method() == Method::POST {
        unported(FROM_A_RUN)
    } else {
        error(StatusCode::METHOD_NOT_ALLOWED, "Use POST.")
    }
}

fn burger_name(name: &str) -> bool {
    !name.is_empty()
        && name.split('-').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

/// Pinned Node's `requiredScope` and `companion/src/routes.ts` for the Skill Burger routes. The path is still
/// percent-encoded here, so an encoded separator stays an admin's.
fn rule(method: &Method, path: &str) -> (Scope, bool) {
    let method = method.as_str();
    let rest = path.strip_prefix("/api/skill-burgers");
    let named = rest
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(burger_name);
    let paths = rest
        .and_then(|rest| rest.strip_prefix('/'))
        .and_then(|rest| rest.strip_suffix("/paths"))
        .is_some_and(burger_name);
    let client = (rest == Some("") && matches!(method, "GET" | "POST"))
        || (named && matches!(method, "GET" | "PATCH" | "DELETE"))
        || (paths && method == "POST")
        || (path == "/api/skill-burger-summary" && method == "POST");
    let companion =
        (rest == Some("") && method == "GET") || (named && matches!(method, "GET" | "DELETE"));
    (if client { Scope::Client } else { Scope::Admin }, companion)
}

/// The app's saved Skill Burgers behind the workspace's gate.
pub(crate) fn burgers_router(desktop: Arc<Desktop>, burgers: Arc<WorkspaceBurgers>) -> Router {
    let rule: Rule = rule;
    Router::new()
        .route("/api/skill-burgers", any(all))
        .route("/api/skill-burgers/{name}", any(one))
        .route("/api/skill-burgers/{name}/runs", any(runs))
        .route("/api/skill-burgers/{name}/fix", any(from_a_run))
        .route("/api/skill-burgers/{name}/paths", any(from_a_run))
        .route("/api/skill-burger-draft", any(from_a_run))
        .route("/api/skill-burger-summary", any(from_a_run))
        .with_state(burgers)
        .layer(axum::middleware::from_fn_with_state(
            Gate { desktop, rule },
            gate,
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(method: Method, path: &str) -> (bool, bool) {
        let (scope, companion) = rule(&method, path);
        (matches!(scope, Scope::Client), companion)
    }

    #[test]
    fn scopes_and_phones_are_pinned_nodes() {
        assert_eq!(scope(Method::GET, "/api/skill-burgers"), (true, true));
        assert_eq!(scope(Method::POST, "/api/skill-burgers"), (true, false));
        assert_eq!(scope(Method::GET, "/api/skill-burgers/a-b1"), (true, true));
        assert_eq!(scope(Method::DELETE, "/api/skill-burgers/a"), (true, true));
        assert_eq!(scope(Method::PATCH, "/api/skill-burgers/a"), (true, false));
        assert_eq!(
            scope(Method::POST, "/api/skill-burgers/a/paths"),
            (true, false)
        );
        for path in [
            "/api/skill-burgers/a%2Fruns",
            "/api/skill-burgers/a--b",
            "/api/skill-burgers/a/runs",
            "/api/skill-burgers/",
        ] {
            assert_eq!(scope(Method::GET, path), (false, false), "{path}");
        }
        assert_eq!(
            scope(Method::POST, "/api/skill-burgers/a/fix"),
            (false, false)
        );
        assert_eq!(
            scope(Method::POST, "/api/skill-burger-draft"),
            (false, false)
        );
    }

    #[test]
    fn a_step_that_opens_a_page_fails_as_for_a_bot_without_a_browser() {
        let doors = NoDoors;
        let answer = doors.call("browser", "/x", None, &Stop::default());
        assert!(!answer.ok);
        assert_eq!(answer.body["error"], "this bot's browser isn't available");
        let answer = doors.call("computer", "/x", None, &Stop::default());
        assert!(!answer.ok && answer.body.get("error").is_none());
    }
}
