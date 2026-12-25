use std::path::PathBuf;
use std::sync::{Arc, Weak};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use omb_backend::registry::{self, Part};
use omb_backend::skills::all_bots::ReachedBot;
use omb_backend::skills::bot::{BotSkills, SkillBot, SkillsSource, TaskPlace};
use omb_backend::skills::library::{DepartmentSource, Library, RenameBot};
use omb_backend::skills::manage::SkillCards;
use omb_backend::skills::migration::{SweepBot, boot_sweep, rollback_sweep};
use omb_backend::skills::native::Engine;
use omb_backend::skills::own::OwnSkills;
use omb_backend::skills::share_routes::ShareRoutes;
use serde_json::{Value, json};
use tower::ServiceExt;

use super::gate::{Gate, Rule, Scope, gate};
use super::skill_tools::WorkspaceCards;
use crate::desktop::Desktop;
use crate::workspace::Workspace;
use crate::workspace::department_file as departments;

const ENGINE: &str = "an engine instance that config.json does not define";
const OTHER_COMPUTER: &str = "a bot that runs on another computer";
const DRIVE: &str = "a folder on a drive macOS asks about first";
const NO_HOME: &str = "a server without a home folder";

/// What the Skills page and `skills_list` read about a bot and the server: the stored records and `config.json`.
#[derive(Clone)]
pub(crate) struct WorkspaceSkills {
    pub(crate) workspace: Weak<Workspace>,
    pub(crate) directory: PathBuf,
}

fn skill_bot(bot: &Value) -> Option<SkillBot> {
    let text = |key: &str| bot[key].as_str().map(str::to_owned);
    Some(SkillBot {
        id: text("id")?,
        thread_id: text("threadId")?,
        name: text("name").unwrap_or_default(),
        color: text("color"),
        description: text("description"),
        soul: text("soul"),
        section: text("section"),
        cwd: text("cwd").filter(|cwd| !cwd.is_empty()),
        instance_id: bot["modelSelection"]["instanceId"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        assigned_skills: bot["assignedSkills"].as_array().map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        }),
        created_at: bot["createdAt"].as_f64(),
    })
}

fn flag(config: &Value, key: &str) -> Option<bool> {
    config["features"][key].as_bool()
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null | Value::Bool(false)) => false,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(number)) => number.as_f64() != Some(0.0),
        Some(_) => true,
    }
}

impl WorkspaceSkills {
    pub(super) fn config(&self) -> Value {
        std::fs::read(self.directory.join("config.json"))
            .ok()
            .and_then(|bytes| omb_backend::json_input::from_slice(&bytes).ok())
            .unwrap_or(Value::Null)
    }

    pub(super) fn roster(&self) -> Vec<Value> {
        registry::read_part(&self.directory, Part::Bots)
            .ok()
            .and_then(|bots| bots.as_array().cloned())
            .unwrap_or_default()
    }

    pub(super) fn raw_bot(&self, id: &str) -> Option<Value> {
        let bots = registry::read_part(&self.directory, Part::Bots).ok()?;
        bots.as_array()?.iter().find(|bot| bot["id"] == id).cloned()
    }

    fn engine_of(&self, config: &Value, instance: &str) -> Option<Engine> {
        let entry = config["instances"].get(instance)?;
        Some(Engine {
            driver_kind: entry["driver"].as_str()?.to_owned(),
            environment: entry["environment"]
                .as_object()
                .cloned()
                .unwrap_or_default(),
        })
    }

    /// The driver and the instance of the engine that a turn of the bot in this conversation runs on.
    pub(super) fn engine_in(&self, id: &str, thread: &str) -> Option<(String, String)> {
        let bot = self.raw_bot(id)?;
        let task = bot["tasks"]
            .as_array()
            .and_then(|tasks| tasks.iter().find(|task| task["threadId"] == thread));
        let instance = task
            .and_then(|task| task["modelSelection"]["instanceId"].as_str())
            .or_else(|| bot["modelSelection"]["instanceId"].as_str())?;
        let engine = self.engine_of(&self.config(), instance)?;
        Some((engine.driver_kind, instance.to_owned()))
    }

    /// What this server cannot answer as pinned Node does for the bot, whichever route asks.
    pub(super) fn unported_for(&self, id: &str, thread: Option<&str>) -> Option<&'static str> {
        let bot = self.raw_bot(id)?;
        let config = self.config();
        let instance = bot["modelSelection"]["instanceId"]
            .as_str()
            .unwrap_or_default();
        if self.engine_of(&config, instance).is_none() {
            return Some(ENGINE);
        }
        if ["computer", "cloudBackend", "vpsAlias"]
            .iter()
            .any(|key| truthy(bot.get(*key)))
            || self.directory.join("team-computers.json").exists()
        {
            return Some(OTHER_COMPUTER);
        }
        if std::env::var_os("HOME").is_none_or(|home| home.is_empty()) {
            return Some(NO_HOME);
        }
        let task_cwd = thread.and_then(|thread| {
            bot["tasks"]
                .as_array()?
                .iter()
                .find(|task| task["threadId"] == thread)?
                .get("cwd")?
                .as_str()
                .map(str::to_owned)
        });
        let on_drive = |cwd: &str| cfg!(target_os = "macos") && cwd.starts_with("/Volumes/");
        let drives = bot["cwd"].as_str().is_some_and(on_drive)
            || task_cwd.as_deref().is_some_and(on_drive)
            || bot["tasks"].as_array().is_some_and(|tasks| {
                tasks
                    .iter()
                    .any(|task| task["cwd"].as_str().is_some_and(on_drive))
            });
        drives.then_some(DRIVE)
    }

    /// `store.patchBot(id, { assignedSkills })`: saved in the bot's record under the workspace's writer, shown and announced as a
    /// change of the bot.
    fn save_assigned(&self, bot_id: &str, assigned: &[String]) -> std::io::Result<()> {
        let closing = || std::io::Error::other("the workspace is not writable");
        let workspace = self.workspace.upgrade().ok_or_else(closing)?;
        let writes = workspace.writes.get().ok_or_else(closing)?;
        let held = writes.writable.lease.blocking_lock();
        let thread = self
            .raw_bot(bot_id)
            .and_then(|bot| bot["threadId"].as_str().map(str::to_owned))
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such bot"))?;
        let names = json!(assigned);
        registry::patch_bot_fields(
            &held,
            bot_id,
            &thread,
            &[("assignedSkills", Some(names.clone()))],
        )?;
        let mut patch = serde_json::Map::new();
        patch.insert("assignedSkills".into(), names);
        if let Some(mut stored) = writes.writable.stored() {
            stored.profile(bot_id, &patch);
        }
        let mut state = workspace.state.lock().expect("workspace lock");
        let shown = state.snapshot["bots"]
            .as_array()
            .and_then(|bots| bots.iter().find(|bot| bot["id"] == bot_id))
            .cloned();
        if let Some(changed) = shown {
            workspace.publish(&mut state, crate::workspace::writable::settings(&changed));
        }
        Ok(())
    }

    /// `sharedMembership` with the sign-in list in `config.json` or the environment.
    pub(super) fn shared_membership(&self, config: &Value) -> bool {
        let named = std::env::var("OMB_SIGNIN_MEMBER_EMAILS")
            .map(|value| {
                value
                    .split([',', ' ', '\n', '\t'])
                    .any(|part| !part.is_empty())
            })
            .unwrap_or(false);
        named
            || config["signIn"]["members"]
                .as_array()
                .is_some_and(|members| !members.is_empty())
    }

    /// Whether pinned Node marks an own skill with `canUseOnAllBots`: the bot has a home of its own scope and the server is
    /// not shared by several people.
    pub(super) fn offers_all_bots(&self, bot: &Value) -> bool {
        !truthy(bot.get("home")) && !self.shared_membership(&self.config())
    }
}

impl SkillsSource for WorkspaceSkills {
    fn bot(&self, id: &str) -> Option<SkillBot> {
        skill_bot(&self.raw_bot(id)?)
    }

    fn bots(&self) -> Option<Vec<SkillBot>> {
        let bots = registry::read_part(&self.directory, Part::Bots).ok()?;
        Some(bots.as_array()?.iter().filter_map(skill_bot).collect())
    }

    /// Off a team every bot that lives on this server, and none on a server that several people share.
    fn all_bots(&self, bot_id: &str) -> Option<Vec<ReachedBot>> {
        if self.shared_membership(&self.config()) {
            return None;
        }
        let bots = registry::read_part(&self.directory, Part::Bots).ok()?;
        let reached: Vec<ReachedBot> = bots
            .as_array()?
            .iter()
            .filter(|bot| !truthy(bot.get("home")))
            .filter_map(|bot| {
                Some(ReachedBot {
                    id: bot["id"].as_str()?.to_owned(),
                    name: bot["name"].as_str().unwrap_or_default().to_owned(),
                })
            })
            .collect();
        reached
            .iter()
            .any(|bot| bot.id == bot_id)
            .then_some(reached)
    }

    fn patch_assigned(&self, bot_id: &str, assigned: Vec<String>) {
        if let Err(cause) = self.save_assigned(bot_id, &assigned) {
            eprintln!("[skills-library] could not save the skills assigned to a bot: {cause}");
        }
    }

    fn department_keys(&self) -> Vec<(String, String)> {
        let file = departments::read(&self.directory);
        file.sections()
            .into_iter()
            .filter_map(|name| {
                let key = file.memory_keys.get(&name)?.as_str()?.to_owned();
                Some((name, key)).filter(|(_, key)| !key.is_empty())
            })
            .collect()
    }

    fn sections(&self) -> Option<Vec<String>> {
        Some(departments::read(&self.directory).sections())
    }

    fn ensure_department_key(&self, name: &str) -> bool {
        let Some(workspace) = self.workspace.upgrade() else {
            return false;
        };
        let Some(writes) = workspace.writes.get() else {
            return false;
        };
        let held = writes.writable.lease.blocking_lock();
        held.ensure_current().is_ok() && departments::ensure_key(&self.directory, name)
    }

    fn task(&self, bot_id: &str, thread_id: &str) -> Option<TaskPlace> {
        let bot = self.raw_bot(bot_id)?;
        let task = bot["tasks"]
            .as_array()?
            .iter()
            .find(|task| task["threadId"] == thread_id)?;
        Some(TaskPlace {
            cwd: task["cwd"].as_str().map(str::to_owned),
            resumed: task["resumeCursors"]
                .as_object()
                .is_some_and(|cursors| !cursors.is_empty()),
        })
    }

    fn engine(&self, instance_id: &str) -> Option<Engine> {
        self.engine_of(&self.config(), instance_id)
    }

    fn claude_user_skills(&self) -> bool {
        flag(&self.config(), "claudeUserSkills") == Some(true)
    }

    fn skills_library(&self) -> bool {
        flag(&self.config(), "skillsLibrary") == Some(true)
    }

    /// Node's `fromPairedDevice`: the mark only narrows, so anyone may set it.
    fn paired_device(&self, headers: &HeaderMap) -> bool {
        headers
            .get("x-openmausbot-companion")
            .is_some_and(|mark| mark == "1")
    }

    fn device_ids(&self, bot: &SkillBot) -> Vec<String> {
        let away = self.raw_bot(&bot.id).is_some_and(|bot| {
            ["computer", "cloudBackend"]
                .iter()
                .any(|key| truthy(bot.get(*key)))
        });
        if away {
            Vec::new()
        } else {
            vec!["local".to_owned()]
        }
    }

    fn section_context(&self, section: &str) -> Option<String> {
        let record = std::fs::read(self.directory.join("section-contexts.json")).ok()?;
        let record: Value = omb_backend::json_input::from_slice(&record).ok()?;
        record["contexts"][omb_backend::js_data::trim(section)]["text"]
            .as_str()
            .map(str::to_owned)
    }

    fn home(&self) -> PathBuf {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default()
    }

    fn env(&self, key: &str) -> Option<String> {
        std::env::var(key).ok()
    }

    fn skill_burger(&self) -> bool {
        flag(&self.config(), "skillBurger") != Some(false)
    }
}

struct Departments<'a>(&'a WorkspaceSkills);

impl DepartmentSource for Departments<'_> {
    fn department_keys(&self) -> Vec<(String, String)> {
        SkillsSource::department_keys(self.0)
    }

    fn sections(&self) -> Option<Vec<String>> {
        SkillsSource::sections(self.0)
    }

    fn ensure_department_key(&self, name: &str) -> bool {
        SkillsSource::ensure_department_key(self.0, name)
    }
}

/// Node's boot: a pending rename is replayed, then the library's sweep runs when it is on and the rollback sweep when it is
/// off. Nothing runs when the bots cannot be read, and a failure is logged and never stops the start.
pub(crate) fn startup_sweeps(skills: &WorkspaceSkills) {
    let Some(bots) = skills.bots() else {
        return;
    };
    let library = Library::new(skills.directory.clone());
    let own = OwnSkills::new(skills.directory.clone());
    let on = skills.skills_library();
    let sweepers: Vec<SweepBot> = bots
        .iter()
        .map(|bot| SweepBot {
            id: bot.id.clone(),
            section: bot.section.clone(),
            assigned_skills: bot.assigned_skills.clone(),
        })
        .collect();
    if on || library.recovery_pending() {
        let renamable: Vec<RenameBot> = bots
            .into_iter()
            .map(|bot| RenameBot {
                id: bot.id,
                created_at: bot.created_at,
                assigned_skills: bot.assigned_skills,
            })
            .collect();
        let patch = |id: &str, names: Vec<String>| skills.patch_assigned(id, names);
        let swept = library
            .recover_rename(Some(&renamable), Some(&patch))
            .map_err(|(why, _)| why)
            .and_then(|_| {
                if !on {
                    return Ok(None);
                }
                let save = |id: &str, names: &[String]| skills.patch_assigned(id, names.to_vec());
                boot_sweep(&own, &library, &sweepers, Some(&save)).map(Some)
            });
        match swept {
            Ok(Some(report)) => {
                let outcomes = report["outcomes"].as_array().map_or(&[][..], Vec::as_slice);
                let applied = outcomes
                    .iter()
                    .filter(|row| row["outcome"] != "skipped")
                    .count();
                if !outcomes.is_empty() {
                    eprintln!(
                        "[skills-library] boot sweep: {applied} skill(s) migrated or deduplicated, {} skipped",
                        outcomes.len() - applied
                    );
                }
            }
            Ok(None) => {}
            Err(why) => eprintln!("[skills-library] boot sweep failed: {why}"),
        }
    }
    if !on {
        let report = rollback_sweep(
            &own,
            &library,
            &sweepers,
            &library.departments(&Departments(skills)),
        );
        let outcomes = report["outcomes"].as_array().map_or(&[][..], Vec::as_slice);
        let restored = outcomes
            .iter()
            .filter(|row| row["outcome"] == "restored")
            .count();
        if !outcomes.is_empty() {
            eprintln!(
                "[skills-library] rollback: {restored} skill copy(ies) restored, {} skipped",
                outcomes.len() - restored
            );
        }
    }
}

enum Class {
    List,
    Named,
    Template,
    Library,
    NoRoute,
}

fn id_segment(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn skill_name(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn classify(method: &Method, path: &str) -> (Option<String>, Class) {
    let verb = method.as_str();
    if let Some(name) = path.strip_prefix("/api/skills-library") {
        let named = name.strip_prefix('/').filter(|name| skill_name(name));
        return match (name, named, verb) {
            ("", _, "GET" | "POST") | (_, Some(_), "GET" | "PATCH") => (None, Class::Library),
            _ => (None, Class::NoRoute),
        };
    }
    let rest = path.strip_prefix("/api/bots/");
    let Some((bot, tail)) = rest.and_then(|rest| rest.split_once('/')) else {
        return (None, Class::NoRoute);
    };
    if !id_segment(bot) {
        return (None, Class::NoRoute);
    }
    let bot = Some(bot.to_owned());
    let named = |prefix: &str| tail.strip_prefix(prefix).filter(|name| skill_name(name));
    let class = match (tail, verb) {
        ("skills", "GET" | "POST") => Class::List,
        ("skills-library", "PUT") => Class::Library,
        ("skill-template", "POST") => Class::Template,
        _ if named("skills/").is_some() && matches!(verb, "GET" | "PATCH" | "DELETE") => {
            Class::Named
        }
        _ if named("skills-library/").is_some() && verb == "DELETE" => Class::Library,
        _ => Class::NoRoute,
    };
    (bot, class)
}

/// Pinned Node's `requiredScope` and `companion/src/routes.ts` for the skill routes.
fn rule(method: &Method, path: &str) -> (Scope, bool) {
    if method == Method::POST
        && path
            .strip_prefix("/api/threads/")
            .and_then(|rest| rest.strip_suffix("/undo"))
            .is_some_and(id_segment)
    {
        return (Scope::Client, false);
    }
    let rest = path.strip_prefix("/api/bots/");
    let companion = rest
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(bot, tail)| {
            id_segment(bot)
                && match (method.as_str(), tail) {
                    ("GET" | "POST", "skills") | ("PUT", "skills-library") => true,
                    ("POST", "skill-template") => true,
                    ("PATCH" | "DELETE", tail) => {
                        tail.strip_prefix("skills/").is_some_and(id_segment)
                    }
                    _ => false,
                }
        });
    (Scope::Admin, companion)
}

struct Front {
    inner: Router,
    skills: WorkspaceSkills,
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

fn no_route(method: &Method, path: &str) -> Response {
    reply(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("no route: {method} {path}") }),
    )
}

fn unported(what: &str) -> Response {
    reply(
        StatusCode::NOT_IMPLEMENTED,
        &json!({ "error": format!("{what} is not ported to the Rust backend, so this call was not answered") }),
    )
}

fn query_value(request: &Request, key: &str) -> Option<String> {
    url::form_urlencoded::parse(request.uri().query()?.as_bytes())
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
}

/// `POST` puts one of the bot's own skills on all of the person's bots, `DELETE` takes a shared one off them.
async fn all_bots(
    State(front): State<Arc<Front>>,
    axum::extract::Path((bot, name)): axum::extract::Path<(String, String)>,
    request: Request,
) -> Response {
    let method = request.method().clone();
    if !matches!(method, Method::POST | Method::DELETE) || !skill_name(&name) {
        return no_route(&method, request.uri().path());
    }
    let path = request.uri().path().to_owned();
    let actor = super::card_answer::actor(&super::card_answer::Caller::of(request.extensions()));
    let source = front.skills.clone();
    tokio::task::spawn_blocking(move || {
        let Some(bot) = SkillsSource::bot(&source, &bot) else {
            return no_route(&method, &path);
        };
        let _actor = omb_backend::skills::decisions::ActorGuard::new(actor);
        let skills = BotSkills::new(source.directory.clone(), source.clone());
        let cards = WorkspaceCards {
            workspace: source.workspace.clone(),
            skills: source.clone(),
        };
        let manage = omb_backend::skills::manage::SkillManage {
            skills: &skills,
            cards: &cards,
        };
        let (status, body) = if method == Method::POST {
            manage.put_on_all_bots(&bot, &name)
        } else {
            manage.take_off_all_bots(&bot, &name)
        };
        reply(
            StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            &body,
        )
    })
    .await
    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn serve(State(front): State<Arc<Front>>, request: Request) -> Response {
    let (method, path) = (request.method().clone(), request.uri().path().to_owned());
    if path == "/api/skills" {
        return if method == Method::GET {
            reply(
                StatusCode::NOT_FOUND,
                &json!({ "error": "Use GET /api/bots/<bot-id>/skills to list a bot's skills." }),
            )
        } else {
            no_route(&method, &path)
        };
    }
    let (bot, class) = classify(&method, &path);
    if matches!(class, Class::Library) {
        return forward(&front, request).await;
    }
    let (Some(bot), Class::List | Class::Named | Class::Template) = (bot, class) else {
        return no_route(&method, &path);
    };
    let thread = query_value(&request, "threadId");
    if let Some(what) = front.skills.unported_for(&bot, thread.as_deref()) {
        return unported(what);
    }
    let listing = method == Method::GET && !path.contains("/skills/");
    if listing
        && !front.skills.skills_library()
        && thread.as_deref().is_some_and(|thread| !thread.is_empty())
        && front.skills.directory.join("skills-library").exists()
    {
        return unported("the saved Skill Burgers in the skills listing");
    }
    let response = forward(&front, request).await;
    if !listing || response.status() != StatusCode::OK {
        return response;
    }
    offer_all_bots(&front.skills, &bot, response).await
}

async fn forward(front: &Front, request: Request) -> Response {
    match front.inner.clone().oneshot(request).await {
        Ok(response) => response,
        Err(never) => match never {},
    }
}

/// `withAllBotsOffer`: each of the bot's own skills that is on carries the mark that lets the page offer it to every bot.
async fn offer_all_bots(skills: &WorkspaceSkills, bot: &str, response: Response) -> Response {
    let (parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 8 * 1024 * 1024).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Some(record) = skills.raw_bot(bot) else {
        return Response::from_parts(parts, bytes.into());
    };
    if !skills.offers_all_bots(&record) {
        return Response::from_parts(parts, bytes.into());
    }
    let Ok(mut listed) = serde_json::from_slice::<Value>(&bytes) else {
        return Response::from_parts(parts, bytes.into());
    };
    let own = omb_backend::skills::own::OwnSkills::new(skills.directory.clone()).list(bot);
    if let Some(list) = listed["skills"].as_array_mut() {
        for skill in list {
            let private = matches!(skill.get("origin"), None | Some(Value::Null))
                || skill["origin"] == "private";
            if own.iter().any(|mine| mine["name"] == skill["name"])
                && skill["enabled"] == true
                && !truthy(skill.get("allBots"))
                && private
                && let Some(skill) = skill.as_object_mut()
            {
                skill.insert("canUseOnAllBots".into(), Value::Bool(true));
            }
        }
    }
    let mut response = Response::from_parts(parts, listed.to_string().into());
    response.headers_mut().remove(header::CONTENT_LENGTH);
    response
}

/// The Share buttons of a learned skill.
struct Share {
    skills: BotSkills,
    cards: WorkspaceCards,
    source: WorkspaceSkills,
}

impl ShareRoutes for Share {
    fn skills(&self) -> &BotSkills {
        &self.skills
    }

    fn cards(&self) -> &dyn SkillCards {
        &self.cards
    }

    fn bot_exists(&self, bot_id: &str) -> bool {
        self.source.raw_bot(bot_id).is_some()
    }

    /// Past the gate the caller is the owner or an admin session, whom `cardAnswerRefusal` never refuses; Rust has no
    /// service-trust loopback.
    fn card_refusal(&self, _: &HeaderMap, _: &str, _: &str) -> Option<String> {
        None
    }
}

fn skills_share_router(skills: &WorkspaceSkills) -> Router {
    let share = Arc::new(Share {
        skills: BotSkills::new(skills.directory.clone(), skills.clone()),
        cards: WorkspaceCards {
            workspace: skills.workspace.clone(),
            skills: skills.clone(),
        },
        source: skills.clone(),
    });
    omb_backend::skills::share_routes::router(share)
}

async fn undo(
    State(skills): State<WorkspaceSkills>,
    axum::extract::Path(thread): axum::extract::Path<String>,
    request: Request,
) -> Response {
    let caller = super::card_answer::Caller::of(request.extensions());
    let body = match axum::body::to_bytes(request.into_body(), 64 * 1024).await {
        Err(_) => {
            return reply(
                StatusCode::PAYLOAD_TOO_LARGE,
                &json!({ "error": "body too large" }),
            );
        }
        Ok(bytes) if bytes.is_empty() => json!({}),
        Ok(bytes) => match omb_backend::json_input::from_slice::<Value>(&bytes) {
            Ok(body) => body,
            Err(_) => {
                return reply(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "invalid JSON body" }),
                );
            }
        },
    };
    let Some(request_id) = body["requestId"].as_str().filter(|id| !id.is_empty()) else {
        return reply(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "requestId is required" }),
        );
    };
    let request_id = request_id.to_owned();
    let Some(workspace) = skills.workspace.upgrade() else {
        return reply(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({ "error": "the workspace is not available" }),
        );
    };
    let directory = skills.directory.clone();
    let Ok((status, body)) = tokio::task::spawn_blocking(move || {
        if let Some(refused) = super::card_answer::refusal(&skills, &caller, &thread, &request_id) {
            return (403, json!({ "error": refused }));
        }
        let actor = super::card_answer::actor(&caller);
        super::skill_tools::undo_applied_change(&workspace, &directory, &thread, &request_id, actor)
    })
    .await
    else {
        return reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": "the undo stopped unexpectedly" }),
        );
    };
    reply(
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        &body,
    )
}

/// The Skills page's routes behind the workspace's gate.
pub(crate) fn skills_router(desktop: Arc<Desktop>, skills: WorkspaceSkills) -> Router {
    let inner = BotSkills::new(skills.directory.clone(), skills.clone()).router();
    let share = skills_share_router(&skills);
    let front = Arc::new(Front {
        inner,
        skills: skills.clone(),
    });
    let rule: Rule = rule;
    Router::new()
        .route("/api/skills", any(serve))
        .route("/api/bots/{id}/skills", any(serve))
        .route("/api/bots/{id}/skills/{name}", any(serve))
        .route("/api/bots/{id}/skill-template", any(serve))
        .route("/api/bots/{id}/skills/{name}/all-bots", any(all_bots))
        .route("/api/skills-library", any(serve))
        .route("/api/skills-library/{name}", any(serve))
        .route("/api/bots/{id}/skills-library", any(serve))
        .route("/api/bots/{id}/skills-library/{name}", any(serve))
        .with_state(front)
        .merge(share)
        .merge(
            Router::new()
                .route("/api/threads/{thread}/undo", axum::routing::post(undo))
                .with_state(skills.clone()),
        )
        .layer(axum::middleware::from_fn_with_state(
            Gate { desktop, rule },
            gate,
        ))
}
