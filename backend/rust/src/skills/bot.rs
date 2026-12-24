//! A bot's skills in the order a turn and its Skills page use them (`host/skills-library.ts` `listBotSkills` and
//! `routes/bot-skills.ts` of pinned Node, the library off): its own, the workspace's (every bot, its department, its
//! devices), this computer's, its engine's, then the project's; the first of a name wins.
//!
//! Security: these routes check no session; mount them behind the workspace's gate. Not served: importing a skill
//! (from GitHub, a folder or a template), the skills library, "on all my bots" and the staged writes' review.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use regex::Regex;
use serde_json::{Value, json};

use super::imported::ImportedSkills;
use super::native::{
    self, Engine, NativeChoices, NativeSkill, project_skills, supports_workspace_files,
};
use super::own::OwnSkills;
use super::workspace::{ScopeBot, WorkspaceSkills};

const MAX_BODY_BYTES: usize = 1_000_000;

/// A bot as its skills need it.
#[derive(Clone, Default)]
pub struct SkillBot {
    pub id: String,
    pub thread_id: String,
    pub name: String,
    pub description: Option<String>,
    pub soul: Option<String>,
    pub section: Option<String>,
    pub cwd: Option<String>,
    pub instance_id: String,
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
}

pub struct BotSkills {
    data_dir: PathBuf,
    pub own: OwnSkills,
    pub imported: ImportedSkills,
    pub workspace: WorkspaceSkills,
    pub native_choices: NativeChoices,
    source: Box<dyn SkillsSource>,
}

impl BotSkills {
    pub fn new(data_dir: PathBuf, source: impl SkillsSource + 'static) -> Self {
        Self {
            own: OwnSkills::new(data_dir.clone()),
            imported: ImportedSkills::new(data_dir.clone()),
            workspace: WorkspaceSkills::new(data_dir.clone()),
            native_choices: NativeChoices::new(data_dir.clone()),
            data_dir,
            source: Box::new(source),
        }
    }

    pub fn source(&self) -> &dyn SkillsSource {
        self.source.as_ref()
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
    fn project(&self, bot: &SkillBot, thread_id: &str) -> Vec<NativeSkill> {
        let Some(engine) = self.source.engine(&bot.instance_id) else {
            return Vec::new();
        };
        let files = supports_workspace_files(&engine.driver_kind);
        let vm = if files {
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

    /// `listBotSkills`.
    pub fn list(&self, bot: &SkillBot, thread_id: &str) -> Vec<Value> {
        let own = self.own.list(&bot.id);
        let mut names: Vec<String> = own
            .iter()
            .filter_map(|skill| skill["name"].as_str().map(str::to_owned))
            .collect();
        let devices = self.source.device_ids(bot);
        let workspace = self
            .workspace
            .listings(&Self::scope_bot(bot, &devices), &names);
        names.extend(
            workspace
                .iter()
                .filter_map(|skill| skill["name"].as_str().map(str::to_owned)),
        );
        let imported = self.imported.listings(&bot.id, &names, &self.about(bot));
        let mut listed: Vec<Value> = own.into_iter().chain(workspace).chain(imported).collect();
        let mut names: Vec<String> = listed
            .iter()
            .filter_map(|skill| skill["name"].as_str().map(str::to_owned))
            .collect();
        let natives: Vec<NativeSkill> = self
            .natives(bot, thread_id)
            .into_iter()
            .filter(|skill| !names.contains(&skill.name))
            .collect();
        names.extend(natives.iter().map(|skill| skill.name.clone()));
        let project: Vec<NativeSkill> = self
            .project(bot, thread_id)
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

    /// `readBotSkillFile`, the library off.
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
                self.project(bot, &bot.thread_id)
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

fn failed(status: u16, error: impl Into<String>) -> Response {
    reply(
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        &json!({ "error": error.into() }),
    )
}

fn not_ported(what: &str) -> Response {
    failed(
        501,
        format!("{what} is not ported to the Rust backend, so this call was not answered"),
    )
}

fn query_value(request: &Request, key: &str) -> Option<String> {
    let query = request.uri().query()?;
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
}

async fn body_json(body: Body) -> Result<Value, Box<Response>> {
    let bytes = to_bytes(body, MAX_BODY_BYTES)
        .await
        .map_err(|_| Box::new(failed(413, "body too large")))?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    crate::json_input::from_slice(&bytes).map_err(|_| Box::new(failed(400, "invalid JSON body")))
}

fn staged_count(data_dir: &Path, bot_id: &str) -> usize {
    super::files::read_json(
        &data_dir
            .join("skill-state")
            .join(bot_id)
            .join("staged.json"),
    )
    .and_then(|store| {
        store
            .get("writes")
            .and_then(Value::as_object)
            .map(|writes| writes.len())
    })
    .unwrap_or(0)
}

async fn answer(State(skills): State<Arc<BotSkills>>, request: Request) -> Response {
    static ROUTE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A/api/bots/([A-Za-z0-9_-]+)/skills(?:/([a-z0-9-]+))?\z")
            .expect("skills route")
    });
    let path = request.uri().path().to_owned();
    let method = request.method().clone();
    if path == "/api/skills" {
        return if method == Method::GET {
            failed(
                404,
                "Use GET /api/bots/<bot-id>/skills to list a bot's skills.",
            )
        } else {
            StatusCode::NOT_FOUND.into_response()
        };
    }
    let Some(found) = ROUTE.captures(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let bot_id = found[1].to_owned();
    let name = found.get(2).map(|name| name.as_str().to_owned());
    if skills.source.skills_library() && !(method == Method::GET && name.is_some()) {
        return not_ported("the skills library");
    }
    let asked = query_value(&request, "threadId");
    let scope = query_value(&request, "scope");
    let body = if matches!(method, Method::PATCH) {
        Some(body_json(request.into_body()).await)
    } else {
        None
    };
    let skills = skills.clone();
    tokio::task::spawn_blocking(move || {
        handle(
            &skills,
            &method,
            &bot_id,
            name.as_deref(),
            asked,
            scope,
            body,
        )
    })
    .await
    .unwrap_or_else(|error| failed(500, error.to_string()))
}

fn handle(
    skills: &BotSkills,
    method: &Method,
    bot_id: &str,
    name: Option<&str>,
    asked: Option<String>,
    scope: Option<String>,
    body: Option<Result<Value, Box<Response>>>,
) -> Response {
    let source = skills.source();
    match (method.clone(), name) {
        (Method::GET, None) => {
            let Some(bot) = source.bot(bot_id) else {
                return failed(404, "no such bot");
            };
            let thread = asked
                .filter(|asked| !asked.is_empty() && source.task(&bot.id, asked).is_some())
                .unwrap_or_else(|| bot.thread_id.clone());
            if staged_count(&skills.data_dir, &bot.id) > 0 {
                return not_ported("the staged skill writes' review");
            }
            reply(
                StatusCode::OK,
                &json!({ "skills": skills.list(&bot, &thread), "staged": [] }),
            )
        }
        (Method::POST, None) => not_ported("importing a skill"),
        (Method::GET, Some(name)) => {
            if source.skills_library() {
                return not_ported("the skills library");
            }
            match source.bot(bot_id).and_then(|bot| skills.read(&bot, name)) {
                Some(text) => reply(StatusCode::OK, &json!({ "text": text })),
                None => failed(404, "no such skill"),
            }
        }
        (Method::PATCH, Some(name)) => {
            let body = match body.expect("read for PATCH") {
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
            toggle(skills, bot_id, name, enabled)
        }
        (Method::DELETE, Some(name)) => remove(skills, bot_id, name, scope.as_deref()),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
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
            return reply(StatusCode::OK, &json!({ "skill": toggled }));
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
                Ok(skill) => reply(
                    StatusCode::OK,
                    &skill.map_or_else(|| json!({}), |skill| json!({ "skill": skill })),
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
                Some(skill) => reply(StatusCode::OK, &json!({ "skill": skill })),
                None => failed(404, "no such skill"),
            };
        }
    }
    match skills.own.set_enabled(bot_id, name, enabled) {
        Ok(skill) => reply(StatusCode::OK, &json!({ "skill": skill })),
        Err(error) => failed(404, error),
    }
}

fn remove(skills: &BotSkills, bot_id: &str, name: &str, scope: Option<&str>) -> Response {
    let Some(bot) = skills.source().bot(bot_id) else {
        return failed(404, "no such bot");
    };
    let removed = match skills.own.remove(&bot.id, name) {
        Ok(()) => return reply(StatusCode::OK, &json!({ "ok": true })),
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
                return reply(
                    StatusCode::OK,
                    &json!({ "ok": true, "scope": "all-bots", "sourceFilesTouched": false }),
                );
            }
            match skills.imported.remove_for_bot(&bot.id, name) {
                Err(error) => failed(404, error),
                Ok(()) => reply(
                    StatusCode::OK,
                    &json!({ "ok": true, "scope": "bot", "sourceFilesTouched": false }),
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
