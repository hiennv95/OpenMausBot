//! A bot's skills in the order a turn and its Skills page use them (`host/skills-library.ts` `listBotSkills` and
//! `routes/bot-skills.ts` of pinned Node): its own and, while the skills library is on, its library skills; the
//! workspace's (every bot, its department, its devices); this computer's; its engine's; then the project's. The first of
//! a name wins. The routes also add a skill from a folder or a template, and manage the skills library.
//!
//! Security: these routes check no session; mount them behind the workspace's gate. Not served: importing from GitHub
//! or skills.sh (the outside network) and "on all my bots" (Team Cloud).

use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use base64::Engine as _;
use regex::Regex;
use serde_json::{Map, Value, json};

use super::folder::{self, FolderFile};
use super::imported::ImportedSkills;
use super::library::{DepartmentSource, Install, Library, LibraryBot, RenameBot};
use super::md::{parse_skill_md, scan_skill_text};
use super::native::{
    self, Engine, NativeChoices, NativeSkill, project_skills, supports_workspace_files,
};
use super::own::OwnSkills;
use super::staged::StagedWrites;
use super::workspace::{ScopeBot, WorkspaceSkills};

const MAX_BODY_BYTES: usize = 1_000_000;
/// `base64Length(SKILL_FOLDER_LIMITS.bytes) + 512 KiB`.
const FOLDER_BODY_BYTES: usize = folder::FOLDER_BYTES.div_ceil(3) * 4 + 512 * 1024;
const LIBRARY_OFF: &str = "skills library is not enabled";

/// A bot as its skills need it.
#[derive(Clone, Default)]
pub struct SkillBot {
    pub id: String,
    pub thread_id: String,
    pub name: String,
    pub color: Option<String>,
    pub description: Option<String>,
    pub soul: Option<String>,
    pub section: Option<String>,
    pub cwd: Option<String>,
    pub instance_id: String,
    /// The library skills assigned to it; None when it has no list.
    pub assigned_skills: Option<Vec<String>>,
    pub created_at: Option<f64>,
}

impl SkillBot {
    fn library_bot(&self) -> LibraryBot {
        LibraryBot {
            id: self.id.clone(),
            section: self.section.clone(),
        }
    }

    fn assigned(&self) -> Vec<String> {
        self.assigned_skills.clone().unwrap_or_default()
    }
}

/// One of the bot's conversations: the folder it works in, and whether a provider holds its session.
pub struct TaskPlace {
    pub cwd: Option<String>,
    pub resumed: bool,
}

/// What the store, the config and the engines know.
pub trait SkillsSource: Send + Sync {
    fn bot(&self, id: &str) -> Option<SkillBot>;
    fn task(&self, bot_id: &str, thread_id: &str) -> Option<TaskPlace>;
    /// The engine instance the bot's new turns run on, with its saved environment.
    fn engine(&self, instance_id: &str) -> Option<Engine>;
    fn claude_user_skills(&self) -> bool;
    fn skills_library(&self) -> bool;
    /// The computers and clouds a bot runs on by default, which device-scoped workspace skills follow.
    fn device_ids(&self, bot: &SkillBot) -> Vec<String>;
    /// The department's shared instructions.
    fn section_context(&self, section: &str) -> Option<String>;
    fn home(&self) -> PathBuf;
    fn env(&self, key: &str) -> Option<String>;
    /// A Local VM workspace for an engine without files of its own; never starts a VM.
    fn vm_workspace(&self, _bot: &SkillBot, _thread_id: &str) -> Option<PathBuf> {
        None
    }
    fn vm_exec_allowed(&self, _bot: &SkillBot) -> bool {
        false
    }
    /// Every bot; None when the bots file could not be read.
    fn bots(&self) -> Option<Vec<SkillBot>> {
        None
    }
    /// Every bot that a skill on all of this bot's person's bots reaches; None where the person has no "all my bots" here.
    fn all_bots(&self, _bot_id: &str) -> Option<Vec<super::all_bots::ReachedBot>> {
        None
    }
    /// Saves a bot's library assignments.
    fn patch_assigned(&self, _bot_id: &str, _assigned: Vec<String>) {}
    /// Each department's name and stable key, in the departments' order (`departmentKeys`).
    fn department_keys(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// The departments' names; None when they can't be read.
    fn sections(&self) -> Option<Vec<String>> {
        Some(Vec::new())
    }
    /// `ensureSectionMemoryKey`: gives a department its key; false when the departments can't be written.
    fn ensure_department_key(&self, _name: &str) -> bool {
        true
    }
    /// `features.skillBurger`, on unless switched off.
    fn skill_burger(&self) -> bool {
        true
    }
    /// The request came from a paired phone, which may not add a skill folder.
    fn paired_device(&self, _headers: &HeaderMap) -> bool {
        false
    }
}

pub(crate) struct Departments<'a>(&'a dyn SkillsSource);

impl DepartmentSource for Departments<'_> {
    fn department_keys(&self) -> Vec<(String, String)> {
        self.0.department_keys()
    }

    fn sections(&self) -> Option<Vec<String>> {
        self.0.sections()
    }

    fn ensure_department_key(&self, name: &str) -> bool {
        self.0.ensure_department_key(name)
    }
}

pub struct BotSkills {
    data_dir: PathBuf,
    pub own: OwnSkills,
    pub imported: ImportedSkills,
    pub workspace: WorkspaceSkills,
    pub native_choices: NativeChoices,
    pub staged: StagedWrites,
    pub library: Library,
    source: Box<dyn SkillsSource>,
}

fn name_of(skill: &Value) -> String {
    skill["name"].as_str().unwrap_or_default().to_owned()
}

impl BotSkills {
    pub fn new(data_dir: PathBuf, source: impl SkillsSource + 'static) -> Self {
        Self {
            own: OwnSkills::new(data_dir.clone()),
            imported: ImportedSkills::new(data_dir.clone()),
            workspace: WorkspaceSkills::new(data_dir.clone()),
            native_choices: NativeChoices::new(data_dir.clone()),
            staged: StagedWrites::new(data_dir.clone()),
            library: Library::new(data_dir.clone()),
            data_dir,
            source: Box::new(source),
        }
    }

    pub fn source(&self) -> &dyn SkillsSource {
        self.source.as_ref()
    }

    pub(crate) fn departments(&self) -> Departments<'_> {
        Departments(self.source.as_ref())
    }

    /// The department a bot is in can change while a turn holds an older record.
    fn live(&self, bot: &SkillBot) -> SkillBot {
        self.source.bot(&bot.id).unwrap_or_else(|| bot.clone())
    }

    fn about(&self, bot: &SkillBot) -> String {
        let context = bot
            .section
            .as_deref()
            .and_then(|section| self.source.section_context(section));
        [
            Some(bot.name.clone()),
            bot.description.clone(),
            bot.soul.clone(),
            bot.section.clone(),
            context,
        ]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
    }

    /// `threadFolder`.
    fn thread_folder(&self, bot: &SkillBot, thread_id: &str) -> Option<PathBuf> {
        let task = self.source.task(&bot.id, thread_id);
        if let Some(cwd) = task.as_ref().and_then(|task| task.cwd.clone()) {
            return Some(PathBuf::from(cwd));
        }
        if task.as_ref().is_some_and(|task| task.resumed) {
            return None;
        }
        Some(bot.cwd.clone().map_or_else(
            || {
                self.data_dir
                    .join("task-workspaces")
                    .join(&bot.id)
                    .join(thread_id)
            },
            PathBuf::from,
        ))
    }

    fn natives(&self, bot: &SkillBot, thread_id: &str) -> Vec<NativeSkill> {
        let Some(engine) = self.source.engine(&bot.instance_id) else {
            return Vec::new();
        };
        let cwd = self.thread_folder(bot, thread_id);
        let env = |key: &str| self.source.env(key);
        native::native_skills(
            &engine,
            self.source.claude_user_skills(),
            cwd.as_deref(),
            &self.source.home(),
            &env,
        )
    }

    /// `projectForListing`.
    fn project(&self, bot: &SkillBot, thread_id: &str, include_vm: bool) -> Vec<NativeSkill> {
        let Some(engine) = self.source.engine(&bot.instance_id) else {
            return Vec::new();
        };
        let files = supports_workspace_files(&engine.driver_kind);
        let vm = if files || !include_vm {
            None
        } else {
            self.source.vm_workspace(bot, thread_id)
        };
        if !files && (vm.is_none() || !self.source.vm_exec_allowed(bot)) {
            return Vec::new();
        }
        let Some(folder) = self.thread_folder(bot, thread_id) else {
            return Vec::new();
        };
        project_skills(
            &engine,
            &folder,
            &self.data_dir,
            &self.source.home(),
            vm.as_deref(),
        )
    }

    fn scope_bot<'a>(bot: &'a SkillBot, devices: &'a [String]) -> ScopeBot<'a> {
        ScopeBot {
            id: &bot.id,
            section: bot.section.as_deref(),
            device_ids: devices,
        }
    }

    /// `ownSkills`: the bot's own skills, and its library skills while the library is on (`resolveBotSkills`).
    fn own_skills(&self, bot: &SkillBot) -> Vec<Value> {
        let own = super::all_bots::own_list(self, &bot.id);
        if !self.source.skills_library() {
            return own;
        }
        let live = self.live(bot);
        let owned: Vec<String> = own.iter().map(name_of).collect();
        let library = self.library.skills_for_bot(
            &live.library_bot(),
            &live.assigned(),
            &owned,
            &self.departments(),
        );
        own.into_iter().chain(library).collect()
    }

    /// `hasLibrarySkill`: by assignment only, never by name alone.
    fn has_library_skill(&self, bot: &SkillBot, name: &str) -> bool {
        let live = self.live(bot);
        let grant = self.library.grant_for(
            &live.library_bot(),
            &live.assigned(),
            &self.library.departments(&self.departments()),
        );
        self.library
            .list()
            .iter()
            .any(|skill| skill["name"] == name && grant(skill).is_some())
    }

    /// `listBotSkills`.
    pub fn list(&self, bot: &SkillBot, thread_id: &str) -> Vec<Value> {
        self.list_with(bot, thread_id, true)
    }

    /// `listBotSkills(bot, threadId, includeVm)`.
    pub fn list_with(&self, bot: &SkillBot, thread_id: &str, include_vm: bool) -> Vec<Value> {
        let own = self.own_skills(bot);
        let mut names: Vec<String> = own.iter().map(name_of).collect();
        let devices = self.source.device_ids(bot);
        let workspace = self
            .workspace
            .listings(&Self::scope_bot(bot, &devices), &names);
        names.extend(workspace.iter().map(name_of));
        let imported = self.imported.listings(&bot.id, &names, &self.about(bot));
        let mut listed: Vec<Value> = own.into_iter().chain(workspace).chain(imported).collect();
        let mut names: Vec<String> = listed.iter().map(name_of).collect();
        let natives: Vec<NativeSkill> = self
            .natives(bot, thread_id)
            .into_iter()
            .filter(|skill| !names.contains(&skill.name))
            .collect();
        names.extend(natives.iter().map(|skill| skill.name.clone()));
        let project: Vec<NativeSkill> = self
            .project(bot, thread_id, include_vm)
            .into_iter()
            .filter(|skill| !names.contains(&skill.name))
            .collect();
        let denied = self.native_choices.denied(&bot.id, &self.imported);
        listed.extend(
            natives
                .iter()
                .map(|skill| native::listing(skill, !denied.contains(&skill.name), "native")),
        );
        listed.extend(
            project
                .iter()
                .map(|skill| native::listing(skill, true, "project")),
        );
        listed
    }

    /// `listBotSkillsWithOrigin`: the bot's own skills, its library skills with why it has them, and the library's
    /// others.
    fn list_with_origin(&self, bot: &SkillBot) -> (Vec<Value>, Vec<Value>) {
        let own = super::all_bots::own_list(self, &bot.id);
        let owned: Vec<String> = own.iter().map(name_of).collect();
        let grant = self.library.grant_for(
            &bot.library_bot(),
            &bot.assigned(),
            &self.library.departments(&self.departments()),
        );
        let mut skills: Vec<Value> = own
            .into_iter()
            .map(|mut skill| {
                skill["origin"] = json!("private");
                skill
            })
            .collect();
        let mut library = Vec::new();
        for mut entry in self.library.list() {
            if owned.contains(&name_of(&entry)) {
                continue;
            }
            match grant(&entry) {
                Some(via) => {
                    entry["origin"] = json!("library");
                    entry["via"] = json!(via.as_str());
                    skills.push(entry);
                }
                None => library.push(entry),
            }
        }
        (skills, library)
    }

    /// `workflowSkillListings`: the saved burgers this bot can run beside its own skills, newest first.
    fn burger_listings(&self, bot: &SkillBot, taken: &[String]) -> Vec<Value> {
        let opted_out = self.library.opt_outs(&bot.id);
        let index = self.library.index();
        let mut burgers: Vec<(String, Value)> = self
            .library
            .list()
            .into_iter()
            .filter(|skill| {
                skill["enabled"] == true
                    && skill["tags"]
                        .as_array()
                        .is_some_and(|tags| tags.iter().any(|tag| tag == "workflow"))
            })
            .filter(|skill| {
                crate::skill_burger::store::library_burger(&self.library, &name_of(skill)).is_some()
            })
            .map(|skill| {
                let saved = index[&name_of(&skill)]["importedAt"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                (saved, skill)
            })
            .collect();
        burgers.sort_by(|a, b| b.0.cmp(&a.0));
        burgers
            .into_iter()
            .map(|(_, skill)| skill)
            .filter(|skill| {
                let name = name_of(skill);
                !opted_out.contains(&name) && !taken.contains(&name)
            })
            .collect()
    }

    /// `readBotSkillFile`.
    pub fn read(&self, bot: &SkillBot, name: &str) -> Option<String> {
        if let Some(text) = self.own.read_file(&bot.id, name) {
            return Some(text);
        }
        if self
            .own
            .list(&bot.id)
            .iter()
            .any(|skill| skill["name"] == name)
        {
            return None;
        }
        if self.source.skills_library() && self.has_library_skill(bot, name) {
            return self.library.read_file(name);
        }
        let devices = self.source.device_ids(bot);
        if let Some(text) = self
            .workspace
            .read_for_bot(&Self::scope_bot(bot, &devices), name)
        {
            return Some(text);
        }
        if self.imported.index().contains_key(name) {
            return self.imported.read_file(name);
        }
        let native = self
            .natives(bot, &bot.thread_id)
            .into_iter()
            .find(|skill| skill.name == name)
            .or_else(|| {
                self.project(bot, &bot.thread_id, true)
                    .into_iter()
                    .find(|skill| skill.name == name)
            });
        native.as_ref().and_then(native::read_file)
    }

    pub fn router(self) -> Router {
        Router::new()
            .route("/api/skills", any(answer))
            .route("/api/bots/{id}/skills", any(answer))
            .route("/api/bots/{id}/skills/{name}", any(answer))
            .route("/api/bots/{id}/skill-template", any(answer))
            .route("/api/skills-library", any(answer))
            .route("/api/skills-library/{name}", any(answer))
            .route("/api/bots/{id}/skills-library", any(answer))
            .route("/api/bots/{id}/skills-library/{name}", any(answer))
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

fn ok(status: u16, body: Value) -> Response {
    reply(
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        &body,
    )
}

fn failed(status: u16, error: impl Into<String>) -> Response {
    ok(status, json!({ "error": error.into() }))
}

fn passed_on() -> Response {
    StatusCode::NOT_FOUND.into_response()
}

fn not_ported(what: &str) -> Response {
    failed(
        501,
        format!("{what} is not ported to the Rust backend, so this call was not answered"),
    )
}

fn query_value(query: Option<&str>, key: &str) -> Option<String> {
    url::form_urlencoded::parse(query?.as_bytes())
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
}

async fn body_json(body: Body, limit: usize) -> Result<Value, (u16, String)> {
    let bytes = to_bytes(body, limit)
        .await
        .map_err(|_| (413, "body too large".to_owned()))?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    let text = String::from_utf8_lossy(&bytes);
    crate::json_input::from_slice(text.as_bytes())
        .map_err(|_| (400, "invalid JSON body".to_owned()))
}

/// A route of these and its parts.
enum Route {
    Skills,
    BotSkills(String),
    BotSkill(String, String),
    Template(String),
    Library,
    LibrarySkill(String),
    BotLibrary(String),
    BotLibrarySkill(String, String),
}

fn route_of(path: &str) -> Option<Route> {
    static BOT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\A/api/bots/([A-Za-z0-9_-]+)/(skills|skill-template|skills-library)(?:/([a-z0-9-]+))?\z",
        )
        .expect("bot skills route")
    });
    static LIBRARY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A/api/skills-library(?:/([a-z0-9-]+))?\z").expect("library route")
    });
    if path == "/api/skills" {
        return Some(Route::Skills);
    }
    if let Some(found) = LIBRARY.captures(path) {
        return Some(match found.get(1) {
            Some(name) => Route::LibrarySkill(name.as_str().to_owned()),
            None => Route::Library,
        });
    }
    let found = BOT.captures(path)?;
    let bot = found[1].to_owned();
    let name = found.get(3).map(|name| name.as_str().to_owned());
    match (&found[2], name) {
        ("skills", None) => Some(Route::BotSkills(bot)),
        ("skills", Some(name)) => Some(Route::BotSkill(bot, name)),
        ("skill-template", None) => Some(Route::Template(bot)),
        ("skills-library", None) => Some(Route::BotLibrary(bot)),
        ("skills-library", Some(name)) => Some(Route::BotLibrarySkill(bot, name)),
        _ => None,
    }
}

/// What a handler is given of the request.
struct Asked {
    method: Method,
    query: Option<String>,
    paired: bool,
    body: Option<Result<Value, (u16, String)>>,
}

impl Asked {
    fn query(&self, key: &str) -> Option<String> {
        query_value(self.query.as_deref(), key)
    }

    fn body(&mut self) -> Result<Value, Box<Response>> {
        match self.body.take() {
            Some(Ok(body)) => Ok(body),
            Some(Err((status, error))) => Err(Box::new(failed(status, error))),
            None => Ok(json!({})),
        }
    }
}

async fn answer(State(skills): State<Arc<BotSkills>>, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    let Some(route) = route_of(&path) else {
        return passed_on();
    };
    let method = request.method().clone();
    let query = request.uri().query().map(str::to_owned);
    let paired = skills.source.paired_device(request.headers());
    let reads_body = matches!(method, Method::POST | Method::PATCH | Method::PUT)
        && !matches!(route, Route::Skills);
    let limit = if matches!(route, Route::BotSkills(_))
        && query_value(query.as_deref(), "from").as_deref() == Some("folder")
    {
        FOLDER_BODY_BYTES
    } else {
        MAX_BODY_BYTES
    };
    let body = if reads_body {
        Some(body_json(request.into_body(), limit).await)
    } else {
        None
    };
    let asked = Asked {
        method,
        query,
        paired,
        body,
    };
    tokio::task::spawn_blocking(move || handle(&skills, route, asked))
        .await
        .unwrap_or_else(|error| failed(500, error.to_string()))
}

fn handle(skills: &BotSkills, route: Route, mut asked: Asked) -> Response {
    let method = asked.method.clone();
    let library_on = skills.source.skills_library();
    let library_route = matches!(
        (&route, &method),
        (Route::Library, &Method::GET | &Method::POST)
            | (Route::LibrarySkill(_), &Method::GET | &Method::PATCH)
            | (Route::BotLibrary(_), &Method::PUT)
            | (Route::BotLibrarySkill(_, _), &Method::DELETE)
    );
    if library_route && !library_on {
        return failed(404, LIBRARY_OFF);
    }
    match route {
        Route::Skills => match method {
            Method::GET => failed(
                404,
                "Use GET /api/bots/<bot-id>/skills to list a bot's skills.",
            ),
            _ => passed_on(),
        },
        Route::Template(bot) if method == Method::POST => template(skills, &bot, &mut asked),
        Route::BotSkills(bot) => match method {
            Method::GET => list_route(skills, &bot, asked.query("threadId")),
            Method::POST => add(skills, &bot, &mut asked),
            _ => passed_on(),
        },
        Route::BotSkill(bot, name) => match method {
            Method::GET => match skills
                .source
                .bot(&bot)
                .and_then(|bot| skills.read(&bot, &name))
            {
                Some(text) => ok(200, json!({ "text": text })),
                None => failed(404, "no such skill"),
            },
            Method::PATCH => {
                let body = match asked.body() {
                    Ok(body) => body,
                    Err(response) => return *response,
                };
                let Some(enabled) = body
                    .as_object()
                    .and_then(|body| body.get("enabled"))
                    .and_then(Value::as_bool)
                else {
                    return failed(400, "enabled must be true or false");
                };
                toggle(skills, &bot, &name, enabled)
            }
            Method::DELETE => remove(skills, &bot, &name, asked.query("scope").as_deref()),
            _ => passed_on(),
        },
        Route::Library if method == Method::GET => library_list(skills),
        Route::Library if method == Method::POST => library_import(skills, &mut asked),
        Route::LibrarySkill(name) if method == Method::GET => {
            match skills.library.read_file(&name) {
                Some(text) => ok(200, json!({ "text": text })),
                None => failed(404, "no such skill"),
            }
        }
        Route::LibrarySkill(name) if method == Method::PATCH => {
            library_change(skills, &name, &mut asked)
        }
        Route::BotLibrary(bot) if method == Method::PUT => assign(skills, &bot, &mut asked),
        Route::BotLibrarySkill(bot, name) if method == Method::DELETE => {
            let Some(bot) = skills.source.bot(&bot) else {
                return failed(404, "no such bot");
            };
            match skills.library.unassign(
                &bot.library_bot(),
                &name,
                bot.assigned_skills.as_deref(),
                &skills.departments(),
            ) {
                Err(_) => failed(404, "this bot does not have that library skill"),
                Ok(changed) => {
                    if let Some(names) = changed {
                        skills.source.patch_assigned(&bot.id, names);
                    }
                    ok(200, json!({ "ok": true }))
                }
            }
        }
        _ => passed_on(),
    }
}

fn list_route(skills: &BotSkills, bot_id: &str, asked: Option<String>) -> Response {
    let source = skills.source();
    let Some(bot) = source.bot(bot_id) else {
        return failed(404, "no such bot");
    };
    let raw = asked.filter(|asked| !asked.is_empty());
    let thread = raw
        .clone()
        .filter(|asked| source.task(&bot.id, asked).is_some())
        .unwrap_or_else(|| bot.thread_id.clone());
    let staged = skills.staged.listing(&bot.id, &skills.own);
    if source.skills_library() {
        let (mut listed, library) = skills.list_with_origin(&bot);
        let names: Vec<String> = listed.iter().map(name_of).collect();
        listed.extend(
            skills
                .list(&bot, &thread)
                .into_iter()
                .filter(|skill| !names.contains(&name_of(skill))),
        );
        let mut out = Map::new();
        out.insert("skills".into(), Value::Array(listed));
        out.insert("library".into(), Value::Array(library));
        if let Some(assigned) = source.bot(bot_id).and_then(|bot| bot.assigned_skills) {
            out.insert("assignedSkills".into(), json!(assigned));
        }
        out.insert("staged".into(), json!(staged));
        return ok(200, Value::Object(out));
    }
    let listed = skills.list(&bot, &thread);
    let burgers = if raw.is_some() && source.skill_burger() {
        let enabled: Vec<String> = listed
            .iter()
            .filter(|skill| skill["enabled"] == true)
            .map(name_of)
            .collect();
        skills.burger_listings(&bot, &enabled)
    } else {
        Vec::new()
    };
    let listed: Vec<Value> = listed.into_iter().chain(burgers).collect();
    ok(200, json!({ "skills": listed, "staged": staged }))
}

/// A zod issue for a value of the wrong type.
fn type_issue(path: Value, expected: &str, value: Option<&Value>) -> Value {
    let received = match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    };
    json!({ "expected": expected, "code": "invalid_type", "path": path, "message": format!("Invalid input: expected {expected}, received {received}") })
}

fn size_issue(path: Value, big: bool, bound: usize) -> Value {
    if big {
        json!({ "origin": "string", "code": "too_big", "maximum": bound, "inclusive": true, "path": path, "message": format!("Too big: expected string to have <={bound} characters") })
    } else {
        json!({ "origin": "string", "code": "too_small", "minimum": bound, "inclusive": true, "path": path, "message": format!("Too small: expected string to have >={bound} characters") })
    }
}

/// `botSkillTemplateSchema.safeParse`: the template, or zod's issues as its error message.
fn template_body(body: &Value) -> Result<Map<String, Value>, String> {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[a-z0-9]+(?:-[a-z0-9]+)*\z").expect("template name"));
    let message = |issues: Vec<Value>| serde_json::to_string_pretty(&issues).unwrap_or_default();
    let Some(object) = body.as_object() else {
        return Err(message(vec![type_issue(json!([]), "object", Some(body))]));
    };
    let mut issues = Vec::new();
    let length = |value: &Value| value.as_str().map_or(0, crate::data::js_len);
    let string = |key: &str, min: Option<usize>, max: Option<usize>, issues: &mut Vec<Value>| {
        match object.get(key) {
            Some(value @ Value::String(text)) => {
                if key == "name" && !NAME.is_match(text) {
                    issues.push(json!({ "origin": "string", "code": "invalid_format", "format": "regex", "pattern": "/^[a-z0-9]+(?:-[a-z0-9]+)*$/", "path": [key], "message": "Invalid string: must match pattern /^[a-z0-9]+(?:-[a-z0-9]+)*$/" }));
                }
                if let Some(min) = min.filter(|min| length(value) < *min) {
                    issues.push(size_issue(json!([key]), false, min));
                }
                if let Some(max) = max.filter(|max| length(value) > *max) {
                    issues.push(size_issue(json!([key]), true, max));
                }
            }
            other => issues.push(type_issue(json!([key]), "string", other)),
        }
    };
    string("name", None, Some(64), &mut issues);
    string("description", None, Some(1024), &mut issues);
    match object.get("warnings") {
        None => {}
        Some(Value::Array(warnings)) => {
            for (index, warning) in warnings.iter().enumerate() {
                match warning {
                    Value::String(_) if length(warning) > 2000 => {
                        issues.push(size_issue(json!(["warnings", index]), true, 2000))
                    }
                    Value::String(_) => {}
                    other => issues.push(type_issue(
                        json!(["warnings", index]),
                        "string",
                        Some(other),
                    )),
                }
            }
            if warnings.len() > 100 {
                issues.push(json!({ "origin": "array", "code": "too_big", "maximum": 100, "inclusive": true, "path": ["warnings"], "message": "Too big: expected array to have <=100 items" }));
            }
        }
        other => issues.push(type_issue(json!(["warnings"]), "array", other)),
    }
    string("source", Some(1), Some(2000), &mut issues);
    match object.get("text") {
        Some(Value::String(text)) => {
            if text.len() > 262_144 {
                issues.push(json!({ "code": "custom", "path": ["text"], "message": "Skill exceeds 256 KiB" }));
            }
        }
        other => issues.push(type_issue(json!(["text"]), "string", other)),
    }
    if !object.get("enabled").is_some_and(Value::is_boolean) {
        issues.push(type_issue(
            json!(["enabled"]),
            "boolean",
            object.get("enabled"),
        ));
    }
    let known = [
        "name",
        "description",
        "warnings",
        "source",
        "text",
        "enabled",
    ];
    let unknown: Vec<&String> = object
        .keys()
        .filter(|key| !known.contains(&key.as_str()))
        .collect();
    if !unknown.is_empty() {
        let listed = unknown
            .iter()
            .map(|key| Value::String((*key).clone()).to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let noun = if unknown.len() > 1 { "keys" } else { "key" };
        issues.push(json!({ "code": "unrecognized_keys", "keys": unknown, "path": [], "message": format!("Unrecognized {noun}: {listed}") }));
    }
    if issues.is_empty() {
        Ok(object.clone())
    } else {
        Err(message(issues))
    }
}

/// POST /api/bots/{id}/skill-template: a skill a new bot starts with, switched on only when the template says so.
fn template(skills: &BotSkills, bot_id: &str, asked: &mut Asked) -> Response {
    if skills.source.bot(bot_id).is_none() {
        return failed(404, "no such bot");
    }
    let body = match asked.body() {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let input = match template_body(&body) {
        Ok(input) => input,
        Err(message) => return failed(400, message),
    };
    let text = input["text"].as_str().unwrap_or_default();
    if parse_skill_md(text).map_or(true, |parsed| input["name"] != parsed.name.as_str()) {
        return failed(400, "Skill name does not match its contents");
    }
    let file = FolderFile {
        path: "SKILL.md".into(),
        content: text.as_bytes().to_vec(),
        executable: false,
    };
    let source = input["source"].as_str().unwrap_or_default();
    let installed = match folder::install(&skills.own, bot_id, source, &[file]) {
        Ok(installed) => installed,
        Err(error) => return failed(422, error),
    };
    if input["enabled"] == true {
        let name = input["name"].as_str().unwrap_or_default();
        if let Err(error) = skills.own.set_enabled(bot_id, name, true) {
            return failed(422, error);
        }
    }
    ok(201, json!({ "installed": installed }))
}

/// `localFolderUpload`: the files of one skill folder with their execute bits, or None when the body isn't one.
fn folder_upload(body: &Value) -> Option<Vec<(String, String, bool)>> {
    let object = body.as_object()?;
    if object.keys().any(|key| key != "files") {
        return None;
    }
    let files = object.get("files")?.as_array()?;
    if files.len() > folder::FOLDER_FILES {
        return None;
    }
    let base64_max = folder::FOLDER_FILE_BYTES.div_ceil(3) * 4;
    files
        .iter()
        .map(|file| {
            let file = file.as_object()?;
            if file
                .keys()
                .any(|key| !["path", "base64", "executable"].contains(&key.as_str()))
            {
                return None;
            }
            let path = file.get("path")?.as_str()?;
            let encoded = file.get("base64")?.as_str()?;
            let executable = file.get("executable")?.as_bool()?;
            let length = crate::data::js_len(path);
            if !(1..folder::FOLDER_DEPTH * 256).contains(&length)
                || crate::data::js_len(encoded) > base64_max
            {
                return None;
            }
            Some((path.to_owned(), encoded.to_owned(), executable))
        })
        .collect()
}

/// `Buffer.from(text, "base64")`, accepted only when it encodes back to the same text.
fn strict_base64(text: &str) -> Option<Vec<u8>> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(text)
        .ok()?;
    (base64::engine::general_purpose::STANDARD.encode(&bytes) == text).then_some(bytes)
}

/// POST /api/bots/{id}/skills: a skill from a local folder, switched off until a person reads it.
fn add(skills: &BotSkills, bot_id: &str, asked: &mut Asked) -> Response {
    if skills.source.bot(bot_id).is_none() {
        return failed(404, "no such bot");
    }
    if asked.query("from").as_deref() == Some("folder") {
        if asked.paired {
            return failed(403, "Add a skill folder on your computer.");
        }
        let body = match asked.body() {
            Ok(body) => body,
            Err(response) => return *response,
        };
        let Some(listed) = folder_upload(&body) else {
            return failed(400, "Expected the contents of one skill folder");
        };
        let mut bytes = 0;
        let mut entries = Vec::new();
        for (path, encoded, executable) in listed {
            let Some(content) = strict_base64(&encoded) else {
                return failed(400, "Invalid skill file encoding");
            };
            bytes += content.len();
            if content.len() > folder::FOLDER_FILE_BYTES || bytes > folder::FOLDER_BYTES {
                return failed(413, "The skill folder is too large");
            }
            entries.push(FolderFile {
                path,
                content,
                executable,
            });
        }
        let installed = match folder::install(&skills.own, bot_id, "Local folder", &entries) {
            Ok(installed) => installed,
            Err(error) => return failed(422, error),
        };
        let (take, skipped) = folder::plan(&entries);
        let name = name_of(&installed);
        return ok(
            201,
            json!({ "installed": [installed], "imported": [folder::import_summary(&name, &take, &skipped)], "errors": [] }),
        );
    }
    let body = match asked.body() {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let source = body
        .as_object()
        .and_then(|body| body.get("source"))
        .and_then(Value::as_str);
    if !source.is_some_and(|source| (1..=2000).contains(&crate::data::js_len(source))) {
        return failed(
            400,
            "source must be a GitHub or skills.sh URL, or owner/repo",
        );
    }
    not_ported("importing a skill from GitHub or skills.sh")
}

fn toggle(skills: &BotSkills, bot_id: &str, name: &str, enabled: bool) -> Response {
    let source = skills.source();
    let bot = source.bot(bot_id);
    let shown = bot.as_ref().and_then(|bot| {
        skills
            .list(bot, &bot.thread_id)
            .into_iter()
            .find(|skill| skill["name"] == name)
    });
    if let (Some(bot), Some(shown)) = (&bot, &shown)
        && shown.get("workspaceId").is_some()
    {
        let devices = source.device_ids(bot);
        if let Some(toggled) =
            skills
                .workspace
                .toggle_for_bot(&BotSkills::scope_bot(bot, &devices), name, enabled)
        {
            return ok(200, json!({ "skill": toggled }));
        }
    }
    if let Some(bot) = &bot {
        let imported = match &shown {
            Some(shown) => shown["origin"] == "imported",
            None => skills.imported.index().contains_key(name),
        };
        if imported {
            return match skills.imported.set_enabled(&bot.id, name, enabled) {
                Err(error) => failed(409, error),
                Ok(skill) => ok(
                    200,
                    skill.map_or_else(|| json!({}), |skill| json!({ "skill": skill })),
                ),
            };
        }
        let native = skills
            .list(bot, &bot.thread_id)
            .into_iter()
            .any(|skill| skill["name"] == name && skill["origin"] == "native");
        if native {
            if let Err(error) =
                skills
                    .native_choices
                    .set_enabled(&bot.id, name, enabled, &skills.imported)
            {
                return failed(409, error);
            }
            return match skills
                .list(bot, &bot.thread_id)
                .into_iter()
                .find(|skill| skill["name"] == name)
            {
                Some(skill) => ok(200, json!({ "skill": skill })),
                None => failed(404, "no such skill"),
            };
        }
    }
    match skills.own.set_enabled(bot_id, name, enabled) {
        Ok(skill) => ok(200, json!({ "skill": skill })),
        Err(error) => failed(404, error),
    }
}

fn remove(skills: &BotSkills, bot_id: &str, name: &str, scope: Option<&str>) -> Response {
    let Some(bot) = skills.source().bot(bot_id) else {
        return failed(404, "no such bot");
    };
    // Taking a shared skill off every bot is the all-bots route's; a send or a move deletes only a bot's own skill.
    if super::all_bots::own_list(skills, &bot.id)
        .iter()
        .any(|skill| skill["name"] == name && skill["allBots"] == true)
    {
        return failed(
            409,
            format!(
                "\"{name}\" is on all your bots. Remove it from all of them on this bot's Skills page, or turn it off for this bot."
            ),
        );
    }
    let removed = match skills.own.remove(&bot.id, name) {
        Ok(()) => return ok(200, json!({ "ok": true })),
        Err(error) => error,
    };
    if skills
        .own
        .list(&bot.id)
        .iter()
        .any(|skill| skill["name"] == name)
    {
        return failed(409, removed);
    }
    if skills.source.skills_library()
        && let Ok(changed) = skills.library.unassign(
            &bot.library_bot(),
            name,
            bot.assigned_skills.as_deref(),
            &skills.departments(),
        )
    {
        if let Some(names) = changed {
            skills.source.patch_assigned(&bot.id, names);
        }
        return ok(200, json!({ "ok": true }));
    }
    let origin = skills
        .list(&bot, &bot.thread_id)
        .into_iter()
        .find(|skill| skill["name"] == name)
        .and_then(|skill| {
            skill
                .get("origin")
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
    match origin.as_deref() {
        Some("imported") => {
            if scope.is_some_and(|scope| scope != "bot" && scope != "all-bots") {
                return failed(400, "scope must be bot or all-bots");
            }
            if scope == Some("all-bots") {
                if let Err(error) = skills.imported.purge(name) {
                    return failed(409, error);
                }
                let _ = skills.imported.remove_for_bot(&bot.id, name);
                return ok(
                    200,
                    json!({ "ok": true, "scope": "all-bots", "sourceFilesTouched": false }),
                );
            }
            match skills.imported.remove_for_bot(&bot.id, name) {
                Err(error) => failed(404, error),
                Ok(()) => ok(
                    200,
                    json!({ "ok": true, "scope": "bot", "sourceFilesTouched": false }),
                ),
            }
        }
        Some("native") => failed(
            404,
            format!("\"{name}\" comes from this bot's engine and can't be removed here."),
        ),
        _ => failed(404, removed),
    }
}

/// GET /api/skills-library: every library skill, which bots have it and how often it was used.
fn library_list(skills: &BotSkills) -> Response {
    let index = skills.library.index();
    let usage = skills.library.usage();
    let departments = skills.library.departments(&skills.departments());
    let bots = skills.source.bots().unwrap_or_default();
    let grants: Vec<_> = bots
        .iter()
        .map(|bot| {
            (
                bot,
                skills
                    .library
                    .grant_for(&bot.library_bot(), &bot.assigned(), &departments),
            )
        })
        .collect();
    let listed: Vec<Value> = skills
        .library
        .list()
        .into_iter()
        .map(|listing| {
            let name = name_of(&listing);
            let entry = index.get(&name).cloned().unwrap_or(Value::Null);
            let mut out = Map::new();
            out.insert("name".into(), listing["name"].clone());
            out.insert("description".into(), listing["description"].clone());
            out.insert("source".into(), listing["source"].clone());
            out.insert("enabled".into(), listing["enabled"].clone());
            out.insert("everyBot".into(), json!(entry["everyBot"] == true));
            out.insert("departments".into(), json!(departments.with_skill(&name)));
            out.insert("tags".into(), listing["tags"].clone());
            out.insert(
                "version".into(),
                entry["package"]["release"]
                    .as_str()
                    .map_or(Value::Null, |release| json!(release)),
            );
            out.insert("importedAt".into(), listing["importedAt"].clone());
            for key in ["license", "compatibility"] {
                if let Some(value) = listing.get(key) {
                    out.insert(key.into(), value.clone());
                }
            }
            out.insert("warnings".into(), listing["warnings"].clone());
            let assigned: Vec<Value> = grants
                .iter()
                .filter(|(_, grant)| grant(&listing).is_some())
                .map(|(bot, _)| json!({ "id": bot.id, "name": bot.name }))
                .collect();
            out.insert("assignedBots".into(), Value::Array(assigned));
            if let Some(used) = usage.get(&name) {
                out.insert("usage".into(), used.clone());
            }
            Value::Object(out)
        })
        .collect();
    ok(200, json!({ "skills": listed }))
}

/// POST /api/skills-library: a SKILL.md imported into the library, switched off until it is reviewed.
fn library_import(skills: &BotSkills, asked: &mut Asked) -> Response {
    let body = match asked.body() {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let Some(text) = body
        .as_object()
        .and_then(|body| body.get("text"))
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
    else {
        return failed(400, "text must be the SKILL.md contents to import");
    };
    let parsed = match parse_skill_md(text) {
        Ok(parsed) => parsed,
        Err(error) => return failed(400, error),
    };
    let installed = skills.library.install(Install {
        name: parsed.name.clone(),
        instructions: text.to_owned(),
        source: "local-import".into(),
        license: parsed.license.clone(),
        compatibility: parsed.compatibility.clone(),
        tags: parsed.tags.clone(),
        warnings: scan_skill_text(text)
            .into_iter()
            .map(str::to_owned)
            .collect(),
        ..Install::default()
    });
    match installed {
        Ok(skill) => ok(201, json!({ "skill": skill })),
        Err(error) => failed(422, error),
    }
}

fn is_sha256(value: &Value) -> bool {
    value.as_str().is_some_and(|sha| {
        sha.len() == 64
            && sha
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// PATCH /api/skills-library/{name}: exactly one of enabled, everyBot, departments or rename.
fn library_change(skills: &BotSkills, name: &str, asked: &mut Asked) -> Response {
    const ONE_OF: &str = "send exactly one of enabled, everyBot, departments or rename";
    let body = match asked.body() {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let Some(object) = body.as_object() else {
        return failed(400, ONE_OF);
    };
    let length = |value: &Value| value.as_str().map(crate::data::js_len);
    let valid = object.get("enabled").is_none_or(Value::is_boolean)
        && object.get("everyBot").is_none_or(Value::is_boolean)
        && object.get("departments").is_none_or(|departments| {
            departments.as_array().is_some_and(|departments| {
                departments.len() <= 200
                    && departments
                        .iter()
                        .all(|one| length(one).is_some_and(|n| (1..=60).contains(&n)))
            })
        })
        && object
            .get("rename")
            .is_none_or(|rename| length(rename).is_some_and(|n| (1..=64).contains(&n)))
        && object.get("sha256").is_none_or(is_sha256);
    if !valid {
        return failed(400, ONE_OF);
    }
    let set = ["enabled", "everyBot", "departments", "rename"]
        .iter()
        .filter(|key| object.contains_key(**key))
        .count();
    if set != 1 {
        return failed(400, ONE_OF);
    }
    if let Some(departments) = object.get("departments").and_then(Value::as_array) {
        let departments: Vec<String> = departments
            .iter()
            .filter_map(|one| one.as_str().map(str::to_owned))
            .collect();
        return match skills
            .library
            .set_departments(name, &departments, &skills.departments())
        {
            Err(None) => failed(404, format!("no library skill named \"{name}\"")),
            Err(Some(error)) => failed(422, error),
            Ok(given) => ok(200, json!({ "departments": given })),
        };
    }
    if let Some(to) = object.get("rename").and_then(Value::as_str) {
        let Some(sha256) = object.get("sha256").and_then(Value::as_str) else {
            return failed(400, "sha256 is required to rename a library skill");
        };
        let bots: Option<Vec<RenameBot>> = skills.source.bots().map(|bots| {
            bots.into_iter()
                .map(|bot| RenameBot {
                    id: bot.id,
                    created_at: bot.created_at,
                    assigned_skills: bot.assigned_skills,
                })
                .collect()
        });
        let patch = |bot_id: &str, names: Vec<String>| skills.source.patch_assigned(bot_id, names);
        return match skills
            .library
            .rename(name, to, sha256, bots.as_deref(), &patch)
        {
            Ok(None) => failed(
                409,
                "the skill changed since it was read — read it again first",
            ),
            Err(error) => failed(422, error),
            Ok(Some(renamed)) => {
                skills.library.rename_usage(name, &name_of(&renamed));
                ok(200, json!({ "skill": renamed }))
            }
        };
    }
    let result = match object.get("enabled").and_then(Value::as_bool) {
        Some(enabled) => skills.library.set_review_state(name, enabled),
        None => skills
            .library
            .set_every_bot(name, object["everyBot"] == true),
    };
    match result {
        Ok(skill) => ok(200, json!({ "skill": skill })),
        Err(error) => failed(404, error),
    }
}

/// PUT /api/bots/{id}/skills-library: the bot's assigned library skills.
fn assign(skills: &BotSkills, bot_id: &str, asked: &mut Asked) -> Response {
    if skills.source.bot(bot_id).is_none() {
        return failed(404, "no such bot");
    }
    let body = match asked.body() {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let names = body
        .as_object()
        .and_then(|body| body.get("skills"))
        .and_then(Value::as_array)
        .filter(|names| names.len() <= 200)
        .and_then(|names| {
            names
                .iter()
                .map(|name| {
                    name.as_str()
                        .filter(|name| (1..=64).contains(&crate::data::js_len(name)))
                        .map(str::to_owned)
                })
                .collect::<Option<Vec<String>>>()
        });
    let Some(names) = names else {
        return failed(400, "skills must be a list of skill names");
    };
    let mut unique: Vec<String> = Vec::new();
    for name in names {
        if !unique.contains(&name) {
            unique.push(name);
        }
    }
    let index = skills.library.index();
    let unknown: Vec<&str> = unique
        .iter()
        .filter(|name| !index.contains_key(*name))
        .map(String::as_str)
        .collect();
    if !unknown.is_empty() {
        return failed(422, format!("not in the library: {}", unknown.join(", ")));
    }
    for name in &unique {
        skills.library.set_opt_out(bot_id, name, false);
    }
    skills.source.patch_assigned(bot_id, unique.clone());
    ok(200, json!({ "assignedSkills": unique }))
}
