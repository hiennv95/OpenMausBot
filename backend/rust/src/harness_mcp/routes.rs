use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;

use super::capability::{Capabilities, Capability, Kind};
use super::catalog::catalog;
use super::handoff::{Calling, HandoffSource};
use super::hook;
use super::json::Json;
use super::roster::{self, RosterSource};
use super::session::{self, HistorySource};
use super::threads::{ThreadCall, ThreadSource};
use super::tool_results::{MAX_UNITS, ToolResults};
use crate::memory::learned::{self, AboutMe, Teller};
use crate::memory::store::{Failure, StoreError};

pub const MAX_BODY_BYTES: usize = 1_000_000;
pub const TURN_ENDED_REFUSAL: &str = "This bot turn has already ended (it finished or was stopped), so this call was refused. \
Anything the call started before the turn ended may still have run.";
pub const BOT_API_REFUSAL: &str = "This call came in through the Bot API, so it can only answer from what this bot already knows.";
const ROSTER_UNAVAILABLE: &str = "The bot list could not be read, so no list is given";
const DATA_NOT_PORTED: &str = "Data tools are unavailable: the Rust backend has not ported the data engine, so no data tool call runs here";

/// The backend side of OpenMausBot's own MCP servers and Claude Code hooks: every call carries a turn's capability.
pub struct Harness {
    pub capabilities: Arc<Capabilities>,
    bot_exists: Box<dyn Fn(&str) -> bool + Send + Sync>,
    roster: Option<Box<dyn RosterSource>>,
    tool_results: ToolResults,
    history: Option<Arc<dyn HistorySource>>,
    handoffs: Option<Arc<dyn HandoffSource>>,
    attach: Option<Arc<dyn super::AttachSource>>,
    threads: Option<Arc<dyn ThreadSource>>,
    memory: Option<Arc<dyn MemorySource>>,
    skills: Option<Arc<dyn SkillToolSource>>,
    burgers: Option<Arc<dyn BurgerSource>>,
    #[cfg(feature = "data")]
    data: Option<Arc<crate::data::tools::DataService>>,
    #[cfg(feature = "data")]
    data_shown: Option<DataShown>,
    #[cfg(feature = "data")]
    data_file: Option<DataFile>,
}

#[cfg(feature = "data")]
type DataFile =
    Arc<dyn Fn(&Capability, &str) -> Option<crate::data::load::LoadScope> + Send + Sync>;

#[cfg(feature = "data")]
type DataShown = Arc<dyn Fn(&Capability, &serde_json::Value) + Send + Sync>;

/// What `memory_log` needs to know of a bot and its conversation.
pub trait MemorySource: Send + Sync {
    fn files(&self) -> &crate::memory::MemoryFiles;
    fn memory_enabled(&self, bot_id: &str) -> bool;
    /// Driven by a Cloud guest or from outside: its notes stay in the conversation.
    fn outside_driven(&self, thread_id: &str) -> bool;
    /// A room visible to fewer people than the bot's owner cannot feed the bot's memory.
    fn room_can_feed(&self, bot_id: &str, thread_id: &str) -> bool;
    /// `memorySourceLabel`: `room "<name>"`, `chat "<title>"` or `thread <id>`.
    fn source_label(&self, bot_id: &str, thread_id: &str) -> String;
    /// `threadScoped`: a 1:1 conversation other than the bot's main one keeps its saves in its own notes.
    fn thread_scoped(&self, bot_id: &str, thread_id: &str) -> bool;
    /// Whether the person's own words began this work, so that a forget reaches their About me; `None` where it cannot be told.
    fn owners_own_ask(&self, bot_id: &str, thread_id: &str) -> Option<bool>;
    /// The conversation is an automation's run, or it cannot be told that it is not.
    fn automated(&self, _bot_id: &str, _thread_id: &str) -> bool {
        true
    }
    fn bot_name(&self, _bot_id: &str) -> Option<String> {
        None
    }
    /// Runs `work` over the server's one About me while nothing else can change the settings file, then tells the apps
    /// where it was saved.
    fn with_about_me(&self, _work: AboutMeWork<'_>) -> Result<(), Failure> {
        Err(StoreError::new(
            "unsupported",
            501,
            "not ported to the Rust backend: changing the person's About me".into(),
        )
        .into())
    }
    /// What this conversation's memory rules depend on that the backend cannot decide yet; the call is then refused whole.
    fn unported(&self, _bot_id: &str, _thread_id: &str) -> Option<&'static str> {
        None
    }
}

/// One change of About me.
pub type AboutMeWork<'a> = &'a mut dyn FnMut(&mut dyn AboutMe) -> Result<(), Failure>;

/// What `skills_list` and `skill_manage` need beyond the bot's skills.
pub trait SkillToolSource: Send + Sync {
    fn skills(&self) -> &crate::skills::bot::BotSkills;
    /// Settings → skill authoring (`features.skillAuthoring`, on unless switched off).
    fn authoring_enabled(&self) -> bool;
    /// This turn was started with the right to list and write skills.
    fn turn_writes_skills(&self, capability: &Capability) -> bool;
    /// In a room: Some(whether the turn is a teammate's hand-off).
    fn room_turn(&self, capability: &Capability) -> Option<bool>;
    /// `connectorThread`: the conversation is the bot's own, one of its tasks, or a room it is in.
    fn owns_thread(&self, bot_id: &str, thread_id: &str) -> bool;
    /// MCP servers mounted for the bot, whose skill offers a search would ask for.
    fn has_mcp_servers(&self, bot_id: &str) -> bool;
    /// The conversation's cards, the owner's rule and its language; without them `skill_manage` answers not ported.
    fn cards(&self) -> Option<&dyn crate::skills::manage::SkillCards> {
        None
    }
    /// What this server cannot answer as pinned Node does for the turn; the call is refused whole with 501.
    fn unported(&self, _capability: &Capability) -> Option<&'static str> {
        None
    }
}

/// What `run_workflow` needs: the saved burgers' runs, and the calling turn with the doors its steps go through.
pub trait BurgerSource: Send + Sync {
    fn runs(&self) -> &crate::skill_burger::runs::SkillBurgerRuns;
    fn turn(&self, capability: &Capability) -> Arc<dyn crate::skill_burger::runs::BurgerTurn>;
}

pub const OUTSIDE_STAYS_HERE: &str = "This work came in from outside, so it stays in this conversation and can't reach that one. Finish it here and say plainly what a person would need to do.";

impl Harness {
    pub fn new(bot_exists: impl Fn(&str) -> bool + Send + Sync + 'static) -> Self {
        Self::with_capabilities(Arc::default(), bot_exists)
    }

    pub fn with_capabilities(
        capabilities: Arc<Capabilities>,
        bot_exists: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            capabilities,
            bot_exists: Box::new(bot_exists),
            roster: None,
            tool_results: ToolResults::default(),
            history: None,
            handoffs: None,
            attach: None,
            threads: None,
            memory: None,
            skills: None,
            burgers: None,
            #[cfg(feature = "data")]
            data: None,
            #[cfg(feature = "data")]
            data_shown: None,
            #[cfg(feature = "data")]
            data_file: None,
        }
    }

    /// The bots' memory files; without them `memory_log` answers not ported.
    pub fn with_memory(mut self, memory: impl MemorySource + 'static) -> Self {
        self.memory = Some(Arc::new(memory));
        self
    }

    /// The bots' skills behind `skills_list`; without them it answers not ported.
    pub fn with_skills(mut self, skills: impl SkillToolSource + 'static) -> Self {
        self.skills = Some(Arc::new(skills));
        self
    }

    /// Saved Skill Burgers' runs behind `run_workflow`; without them it answers not ported.
    pub fn with_burgers(mut self, burgers: impl BurgerSource + 'static) -> Self {
        self.burgers = Some(Arc::new(burgers));
        self
    }

    /// The bots and department rule behind the agents server's reads; without it they answer not ported.
    pub fn with_roster(mut self, roster: impl RosterSource + 'static) -> Self {
        self.roster = Some(Box::new(roster));
        self
    }

    /// The conversations behind `session-search` and `session-read`; without them both answer not ported.
    pub fn with_history(mut self, history: impl HistorySource + 'static) -> Self {
        self.history = Some(Arc::new(history));
        self
    }

    /// Where a bot's hand-off to a teammate is recorded and run; without it `coordinate-bots` answers not ported.
    pub fn with_handoffs(mut self, handoffs: impl HandoffSource + 'static) -> Self {
        self.handoffs = Some(Arc::new(handoffs));
        self
    }

    /// Where a bot's `attach_file` is stored and shown; without it `attach-file` answers not ported.
    pub fn with_attach(mut self, attach: impl super::AttachSource + 'static) -> Self {
        self.attach = Some(Arc::new(attach));
        self
    }

    /// Where a bot lists, names, files and closes threads; without it those routes answer not ported.
    pub fn with_threads(mut self, threads: impl ThreadSource + 'static) -> Self {
        self.threads = Some(Arc::new(threads));
        self
    }

    /// The bots' Data databases: without it every Data tool call is refused as unavailable.
    #[cfg(feature = "data")]
    pub fn with_data(mut self, data: Arc<crate::data::tools::DataService>) -> Self {
        self.data = Some(data);
        self
    }

    /// Resolves one data_load file from the authenticated turn.
    #[cfg(feature = "data")]
    pub fn with_data_file(
        mut self,
        file: impl Fn(&Capability, &str) -> Option<crate::data::load::LoadScope> + Send + Sync + 'static,
    ) -> Self {
        self.data_file = Some(Arc::new(file));
        self
    }

    /// Gets the card a turn's `data_show` made, to post into the conversation.
    #[cfg(feature = "data")]
    pub fn with_data_shown(
        mut self,
        shown: impl Fn(&Capability, &serde_json::Value) + Send + Sync + 'static,
    ) -> Self {
        self.data_shown = Some(Arc::new(shown));
        self
    }
}

pub fn router(harness: Arc<Harness>) -> Router {
    Router::new()
        .route("/api/internal/{*rest}", any(internal))
        .with_state(harness)
}

fn json(status: StatusCode, body: &Json) -> Response {
    let text = serde_json::to_string(body).unwrap_or_default();
    (status, [(header::CONTENT_TYPE, "application/json")], text).into_response()
}

fn error(status: StatusCode, message: &str) -> Response {
    json(
        status,
        &Json::Object(vec![("error".to_owned(), Json::text(message))]),
    )
}

fn required_kind(path: &str) -> Kind {
    match path {
        "/api/internal/hook" => Kind::Hooks,
        "/api/internal/browser/mcp" => Kind::Browser,
        "/api/internal/data/mcp" => Kind::Data,
        "/api/internal/email/mcp" => Kind::Email,
        "/api/internal/device/mcp" => Kind::Device,
        "/api/internal/phone/claim" => Kind::Phone,
        "/api/internal/computer-control"
        | "/api/internal/computer/mcp"
        | "/api/internal/computer/journal" => Kind::Computer,
        _ if path.starts_with("/api/internal/lent/mcp/") => Kind::Lent,
        _ if path.starts_with("/api/internal/connectors/") => Kind::Connectors,
        _ => Kind::Agents,
    }
}

/// The opaque bearer is the authority: a request naming another bot or conversation than its record is refused.
fn claimed_identity_refusal(
    fields: &[(String, String)],
    capability: &Capability,
) -> Option<&'static str> {
    let first = |key: &str| {
        fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    };
    let named = |keys: &[&str], own: &str| {
        keys.iter()
            .any(|key| first(key).is_some_and(|value| value != own))
    };
    if named(&["self", "fromBotId", "botId"], &capability.bot_id) {
        return Some("the internal capability belongs to a different bot");
    }
    if named(&["fromThreadId"], &capability.thread_id) {
        return Some("the internal capability belongs to a different conversation");
    }
    None
}

fn body_identity_refusal(body: &Json, capability: &Capability) -> Option<&'static str> {
    let Json::Object(_) = body else {
        return None;
    };
    let differs =
        |key: &str, own: &str| body.get(key).is_some_and(|value| value.js_string() != own);
    if differs("fromBotId", &capability.bot_id) || differs("botId", &capability.bot_id) {
        return Some("the internal capability belongs to a different bot");
    }
    if differs("fromThreadId", &capability.thread_id) || differs("threadId", &capability.thread_id)
    {
        return Some("the internal capability belongs to a different conversation");
    }
    None
}

async fn read_body(body: Body) -> Result<Json, (StatusCode, &'static str)> {
    let bytes = to_bytes(body, MAX_BODY_BYTES)
        .await
        .map_err(|_| (StatusCode::PAYLOAD_TOO_LARGE, "body too large"))?;
    if bytes.is_empty() {
        return Ok(Json::Object(Vec::new()));
    }
    serde_json::from_slice(&bytes).map_err(|_| (StatusCode::BAD_REQUEST, "invalid JSON body"))
}

async fn internal(State(harness): State<Arc<Harness>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path().to_owned();
    let authorization = parts
        .headers
        .get(header::AUTHORIZATION)
        .map(|value| value.as_bytes());
    let Some(capability) = harness
        .capabilities
        .authorize(authorization)
        .or_else(|| harness.capabilities.ended_turn_hooks(authorization))
    else {
        return error(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    if !(harness.bot_exists)(&capability.bot_id) {
        return error(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    if bot_api_thread(&harness, &capability) && !bot_api_route(&parts.method, &path) {
        return error(StatusCode::FORBIDDEN, BOT_API_REFUSAL);
    }
    if capability.kind != required_kind(&path) {
        return error(
            StatusCode::FORBIDDEN,
            "this internal capability cannot access that service",
        );
    }
    let query: Vec<(String, String)> = parts.uri.query().map(url_pairs).unwrap_or_default();
    if let Some(refusal) = claimed_identity_refusal(&query, &capability) {
        return error(StatusCode::FORBIDDEN, refusal);
    }
    if let (Some(call), Some(threads)) = (
        ThreadCall::of(&parts.method, &path, &query),
        harness.threads.clone(),
    ) {
        let (harness, capability) = (harness.clone(), capability.clone());
        return to_the_end(
            async move { thread_call(&harness, &capability, threads, call, body).await },
        )
        .await;
    }
    match (&parts.method, path.as_str()) {
        (&Method::POST, "/api/internal/phone/claim") => {
            match harness.capabilities.claim_phone(&capability) {
                Some(true) => json(
                    StatusCode::OK,
                    &Json::Object(vec![("claimed".into(), Json::Bool(true))]),
                ),
                Some(false) => error(StatusCode::CONFLICT, "another thread is using the phone"),
                None => error(StatusCode::UNAUTHORIZED, "unauthorized"),
            }
        }
        (&Method::GET, "/api/internal/agents") => agents_roster(&harness, &capability),
        (&Method::GET, "/api/internal/room-targets") => room_targets(&harness, &capability),
        (
            &Method::GET,
            path @ ("/api/internal/session-search"
            | "/api/internal/session-read"
            | "/api/internal/rooms"),
        ) => session_history(&harness, &capability, path, query).await,
        (&Method::GET, "/api/internal/tool-result") => {
            read_tool_result(&harness, &capability, &query)
        }
        (&Method::POST, "/api/internal/tool-result") => {
            save_tool_result(&harness, &capability, body).await
        }
        (&Method::POST, "/api/internal/coordinate-bots") => {
            let (harness, capability) = (harness.clone(), capability.clone());
            to_the_end(async move { coordinate_bots(&harness, &capability, body).await }).await
        }
        (&Method::POST, "/api/internal/attach-file") => {
            let (harness, capability) = (harness.clone(), capability.clone());
            to_the_end(async move { attach_file(&harness, &capability, body).await }).await
        }
        (&Method::GET, "/api/internal/assignment-status") => {
            assignment_status(&harness, &capability, &query).await
        }
        (&Method::POST, "/api/internal/data/mcp") => data_mcp(&harness, &capability, body).await,
        (&Method::POST, "/api/internal/memory/log") => {
            memory_log(&harness, &capability, body).await
        }
        (&Method::POST, "/api/internal/memory") => memory_update(&harness, &capability, body).await,
        (&Method::GET, "/api/internal/skills") => skills_list(&harness, &capability, &query).await,
        (&Method::POST, "/api/internal/skills/stage") => {
            skill_stage(&harness, &capability, body).await
        }
        (
            &Method::POST,
            path @ (crate::skill_burger::runs::RUN_PATH
            | crate::skill_burger::runs::RESUME_PATH
            | crate::skill_burger::runs::EDIT_PATH
            | crate::skill_burger::runs::UNDO_PATH),
        ) => burger_run(&harness, &capability, path, body).await,
        (&Method::POST, "/api/internal/hook") => {
            hook_event(&harness, &capability, authorization, body).await
        }
        (method, path) => {
            if method == Method::POST
                && let Ok(body) = read_body(body).await
                && harness.capabilities.is_active(&capability)
                && let Some(refusal) = body_identity_refusal(&body, &capability)
            {
                return error(StatusCode::FORBIDDEN, refusal);
            }
            let needs = super::reading::missing(&path)
                .map(|what| format!(" (needs {what})"))
                .unwrap_or_default();
            error(
                StatusCode::NOT_IMPLEMENTED,
                &format!("not ported to the Rust backend: {method} {path}{needs}"),
            )
        }
    }
}

const SKILL_AUTHORING_OFF: &str = "skill authoring is not enabled in Settings";

/// `roomSkillsRefusal`.
fn room_skills_refusal(handoff: bool) -> String {
    format!(
        "In a room, only the first bot answering a person's message, and a bot it @mentions in that answer, can list or write skills. {}, so carry on without changing skills.",
        if handoff {
            "This turn is a teammate's hand-off"
        } else {
            "This turn is a follow-up"
        }
    )
}

/// The gates `GET /api/internal/skills` and `POST /api/internal/skills/stage` share, in pinned Node's order.
fn skill_gate(source: &dyn SkillToolSource, capability: &Capability) -> Option<Response> {
    if !source.authoring_enabled() {
        return Some(error(StatusCode::FORBIDDEN, SKILL_AUTHORING_OFF));
    }
    if let Some(what) = source.unported(capability) {
        return Some(error(
            StatusCode::NOT_IMPLEMENTED,
            &format!("{what} is not ported to the Rust backend, so this call was not answered"),
        ));
    }
    if !source.turn_writes_skills(capability) {
        let refusal = source.room_turn(capability).map_or_else(
            || "skill authoring is not enabled for this turn".to_owned(),
            room_skills_refusal,
        );
        return Some(error(StatusCode::FORBIDDEN, &refusal));
    }
    None
}

/// `GET /api/internal/skills`: the bot's skills a model may use, and its staged writes.
async fn skills_list(
    harness: &Harness,
    capability: &Capability,
    query: &[(String, String)],
) -> Response {
    let Some(source) = harness.skills.clone() else {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "not ported to the Rust backend: GET /api/internal/skills",
        );
    };
    if let Some(refused) = skill_gate(source.as_ref(), capability) {
        return refused;
    }
    if !source.owns_thread(&capability.bot_id, &capability.thread_id) {
        return error(
            StatusCode::FORBIDDEN,
            "source conversation does not belong to sender",
        );
    }
    let searched = query
        .iter()
        .any(|(key, value)| key == "query" && !crate::js_data::trim(value).is_empty());
    if searched && source.has_mcp_servers(&capability.bot_id) {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "the skills a bot's MCP servers offer are not ported to the Rust backend, so this search was not answered",
        );
    }
    let bot = capability.bot_id.clone();
    let answered = tokio::task::spawn_blocking(move || {
        let skills = source.skills();
        let record = skills.source().bot(&bot)?;
        let listed: Vec<serde_json::Value> = skills
            .list_with(&record, &record.thread_id, false)
            .into_iter()
            .filter(|skill| skill.get("disableModelInvocation") != Some(&serde_json::Value::Bool(true)))
            .collect();
        let listed = match source.cards() {
            Some(cards) => crate::skills::manage::SkillManage { skills, cards }.harness_listing(&bot, listed),
            None => listed,
        };
        let mut body = serde_json::json!({ "skills": listed, "staged": skills.staged.listing(&bot, &skills.own) });
        if searched {
            body["offered"] = serde_json::json!([]);
        }
        Some(body)
    })
    .await;
    match answered {
        Ok(Some(body)) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            body.to_string(),
        )
            .into_response(),
        Ok(None) => error(StatusCode::UNAUTHORIZED, "unauthorized"),
        Err(_) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The bot's skills could not be read",
        ),
    }
}

/// `POST /api/internal/skills/stage`: skill_manage from the bot's turn.
async fn skill_stage(harness: &Arc<Harness>, capability: &Capability, body: Body) -> Response {
    let Some(source) = harness.skills.clone() else {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "not ported to the Rust backend: POST /api/internal/skills/stage",
        );
    };
    if source.cards().is_none() {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "not ported to the Rust backend: POST /api/internal/skills/stage",
        );
    }
    if let Some(refused) = skill_gate(source.as_ref(), capability) {
        return refused;
    }
    let body = match read_body(body).await {
        Ok(body) => body,
        Err((status, message)) => return error(status, message),
    };
    if !harness.capabilities.is_active(capability) {
        return error(StatusCode::UNAUTHORIZED, TURN_ENDED_REFUSAL);
    }
    if let Some(refusal) = body_identity_refusal(&body, capability) {
        return error(StatusCode::FORBIDDEN, refusal);
    }
    let body = serde_json::to_value(&body).unwrap_or_default();
    let (harness, capability) = (harness.clone(), capability.clone());
    let answered = tokio::task::spawn_blocking(move || {
        let skills = source.skills();
        let Some(from) = skills.source().bot(&capability.bot_id) else {
            return (403, serde_json::json!({ "error": "unknown sender" }));
        };
        let cards = source.cards().expect("checked above");
        let owns = source.owns_thread(&capability.bot_id, &capability.thread_id);
        let active = || harness.capabilities.is_active(&capability);
        crate::skills::manage::SkillManage { skills, cards }.stage(
            &crate::skills::manage::Turn {
                from: &from,
                thread_id: &capability.thread_id,
                owns_thread: owns,
                active: &active,
            },
            &body,
        )
    })
    .await;
    match answered {
        Ok((status, body)) => (
            StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            [(header::CONTENT_TYPE, "application/json")],
            body.to_string(),
        )
            .into_response(),
        Err(_) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The bot's skills could not be changed",
        ),
    }
}

struct StopOnDrop(crate::skill_burger::runner::Stop);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// `POST /api/internal/skill-burgers/run`, `/resume`, `/edit` and `/undo`: run_workflow and workflow_edit from the bot's turn.
async fn burger_run(
    harness: &Arc<Harness>,
    capability: &Capability,
    path: &str,
    body: Body,
) -> Response {
    let Some(source) = harness.burgers.clone() else {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            &format!("not ported to the Rust backend: POST {path}"),
        );
    };
    let body = match read_body(body).await {
        Ok(body) => serde_json::to_value(&body).unwrap_or_default(),
        Err((status, message)) => return error(status, message),
    };
    let (capability, path) = (capability.clone(), path.to_owned());
    let stop = crate::skill_burger::runner::Stop::default();
    // A turn that is stopped closes its tools' connections, which drops this handler: the run ends with it.
    let _ends_with_the_call = StopOnDrop(stop.clone());
    let answered = tokio::task::spawn_blocking(move || {
        let turn = source.turn(&capability);
        let runs = source.runs();
        match path.as_str() {
            crate::skill_burger::runs::RESUME_PATH => runs.resume(turn.as_ref(), &body, stop),
            crate::skill_burger::runs::EDIT_PATH => runs.edit(turn.as_ref(), &body),
            crate::skill_burger::runs::UNDO_PATH => runs.undo(turn.as_ref(), &body),
            _ => runs.run(turn.as_ref(), &body, stop),
        }
    })
    .await;
    match answered {
        Ok((status, body)) => (
            StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            [(header::CONTENT_TYPE, "application/json")],
            body.to_string(),
        )
            .into_response(),
        Err(_) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The Skill Burger couldn't run.",
        ),
    }
}

/// Security invariant: a Bot API conversation acts on a stranger's words, so it reaches only its hooks and the paging of
/// its own long results.
fn bot_api_route(method: &Method, path: &str) -> bool {
    matches!(
        (method, path),
        (&Method::GET | &Method::POST, "/api/internal/tool-result")
            | (&Method::POST, "/api/internal/hook")
    )
}

fn bot_api_thread(harness: &Harness, capability: &Capability) -> bool {
    harness
        .roster
        .as_ref()
        .is_some_and(|roster| roster.bot_api_thread(&capability.bot_id, &capability.thread_id))
}

fn agents_roster(harness: &Harness, capability: &Capability) -> Response {
    let Some(source) = &harness.roster else {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "not ported to the Rust backend: GET /api/internal/agents",
        );
    };
    let Some(roster) = source.roster() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, ROSTER_UNAVAILABLE);
    };
    match roster::peers(&roster, &capability.bot_id) {
        Ok(answer) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            answer.to_string(),
        )
            .into_response(),
        Err(roster::Unsupported(what)) => error(
            StatusCode::NOT_IMPLEMENTED,
            &format!("the bot list needs {what}, which the Rust backend has not ported"),
        ),
    }
}

fn room_targets(harness: &Harness, capability: &Capability) -> Response {
    let Some(source) = &harness.roster else {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "not ported to the Rust backend: GET /api/internal/room-targets",
        );
    };
    let Some(roster) = source.roster() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, ROSTER_UNAVAILABLE);
    };
    match super::reading::room_targets(
        source.as_ref(),
        &roster,
        &capability.bot_id,
        &capability.thread_id,
    ) {
        Ok((status, body)) => (
            StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            [(header::CONTENT_TYPE, "application/json")],
            body.to_string(),
        )
            .into_response(),
        Err(roster::Unsupported(what)) => error(
            StatusCode::NOT_IMPLEMENTED,
            &format!("the room targets need {what}, which the Rust backend has not ported"),
        ),
    }
}

async fn session_history(
    harness: &Harness,
    capability: &Capability,
    path: &str,
    query: Vec<(String, String)>,
) -> Response {
    let Some(source) = harness.history.clone() else {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "not ported to the Rust backend: session history",
        );
    };
    let (bot, thread) = (capability.bot_id.clone(), capability.thread_id.clone());
    let path = path.to_owned();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64);
    let answered = tokio::task::spawn_blocking(move || match path.as_str() {
        "/api/internal/session-search" => session::search(source.as_ref(), &thread, &query, now),
        "/api/internal/rooms" => session::rooms(source.as_ref(), &bot, &thread),
        _ => session::read(source.as_ref(), &thread, &query),
    })
    .await;
    match answered {
        Ok((status, body)) => (
            StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            [(header::CONTENT_TYPE, "application/json")],
            body.to_string(),
        )
            .into_response(),
        Err(_) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The conversation history could not be read, so no answer is given",
        ),
    }
}

const SAVED_RESULT_UNAVAILABLE: &str = "Saved result unavailable in this bot's conversation, expired, or offset out of range. Do not repeat an action to retrieve its output.";

fn number(value: usize) -> Json {
    Json::Number(serde_json::Number::from(value as u64))
}

/// `createInternalMemoryRoutes`'s guards, in its order, then the turn's body. A conversation driven from outside may
/// not log; its memory_update becomes a proposal on Node, which this backend has not ported.
async fn memory_request(
    harness: &Harness,
    capability: &Capability,
    body: Body,
    path: &str,
) -> Result<(Arc<dyn MemorySource>, Json), Box<Response>> {
    let Some(memory) = harness.memory.clone() else {
        return Err(Box::new(error(
            StatusCode::NOT_IMPLEMENTED,
            &format!("not ported to the Rust backend: POST {path}"),
        )));
    };
    let (bot, thread) = (&capability.bot_id, &capability.thread_id);
    if !memory.memory_enabled(bot) {
        return Err(Box::new(error(
            StatusCode::FORBIDDEN,
            "Memory is disabled for this bot.",
        )));
    }
    if memory.outside_driven(thread) {
        return Err(Box::new(if path.ends_with("/log") {
            error(StatusCode::FORBIDDEN, OUTSIDE_STAYS_HERE)
        } else {
            error(
                StatusCode::NOT_IMPLEMENTED,
                "not ported to the Rust backend: a memory proposal from a conversation driven from outside",
            )
        }));
    }
    if let Some(what) = memory.unported(bot, thread) {
        return Err(Box::new(error(
            StatusCode::NOT_IMPLEMENTED,
            &format!("not ported to the Rust backend: {what}"),
        )));
    }
    if !memory.room_can_feed(bot, thread) {
        return Err(Box::new(error(
            StatusCode::FORBIDDEN,
            "This room is visible to fewer people than you are, so notes from it can't go into your memory. Keep them in the room.",
        )));
    }
    let body = match read_body(body).await {
        Ok(body) => body,
        Err((status, message)) => return Err(Box::new(error(status, message))),
    };
    if !harness.capabilities.is_active(capability) {
        return Err(Box::new(error(
            StatusCode::UNAUTHORIZED,
            TURN_ENDED_REFUSAL,
        )));
    }
    if let Some(refusal) = body_identity_refusal(&body, capability) {
        return Err(Box::new(error(StatusCode::FORBIDDEN, refusal)));
    }
    Ok((memory, body))
}

fn local_now() -> jiff::civil::DateTime {
    jiff::tz::TimeZone::system().to_datetime(jiff::Timestamp::now())
}

type MemoryAnswer = Result<serde_json::Value, crate::memory::store::Failure>;

fn memory_answer(answered: Result<MemoryAnswer, tokio::task::JoinError>) -> Response {
    match answered {
        Ok(Ok(answer)) => {
            let status = if answer["ok"] == true {
                StatusCode::OK
            } else if answer["code"] == "conflict" {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (
                status,
                [(header::CONTENT_TYPE, "application/json")],
                answer.to_string(),
            )
                .into_response()
        }
        Ok(Err(crate::memory::store::Failure::Store(refused))) => (
            StatusCode::from_u16(refused.status).unwrap_or(StatusCode::BAD_REQUEST),
            [(header::CONTENT_TYPE, "application/json")],
            refused.body().to_string(),
        )
            .into_response(),
        Ok(Err(crate::memory::store::Failure::Io(failed))) => {
            error(StatusCode::INTERNAL_SERVER_ERROR, &failed.to_string())
        }
        Err(failed) => error(StatusCode::INTERNAL_SERVER_ERROR, &failed.to_string()),
    }
}

/// `POST /api/internal/memory`: memory_update from the bot's turn.
async fn memory_update(harness: &Harness, capability: &Capability, body: Body) -> Response {
    let (memory, body) =
        match memory_request(harness, capability, body, "/api/internal/memory").await {
            Ok(found) => found,
            Err(refused) => return *refused,
        };
    let (bot, thread) = (capability.bot_id.clone(), capability.thread_id.clone());
    let body: serde_json::Value = serde_json::to_value(&body).unwrap_or_default();
    let action = body.get("action").and_then(serde_json::Value::as_str);
    let preferring = action == Some("prefer");
    let forgetting = action == Some("forget");
    let answered = tokio::task::spawn_blocking(move || -> MemoryAnswer {
        let now = jiff::Timestamp::now();
        let today = local_now().strftime("%Y-%m-%d").to_string();
        if preferring {
            let teller_name = memory.bot_name(&bot).unwrap_or_default();
            let teller = Teller {
                bot_id: &bot,
                bot_name: &teller_name,
                today: &today,
                now_ms: now.as_millisecond(),
            };
            return prefer(memory.as_ref(), &thread, &teller, &body);
        }
        let mut about_me = Vec::new();
        if forgetting && let Some(passage) = body.get("oldText").and_then(serde_json::Value::as_str)
        {
            match memory.owners_own_ask(&bot, &thread) {
                Some(true) => memory.with_about_me(&mut |held| {
                    about_me = learned::forget(memory.files().data_dir(), held, passage)?
                        .unwrap_or_default();
                    Ok(())
                })?,
                Some(false) => {}
                None => {
                    return Err(unsupported(
                        "forgetting where it cannot be told who asked for it",
                    ));
                }
            }
        }
        let source = memory.source_label(&bot, &thread);
        let scoped = memory
            .thread_scoped(&bot, &thread)
            .then_some(thread.as_str());
        let stamp = crate::memory::update::Stamp {
            today: &today,
            source: &source,
        };
        let mut answer = memory
            .files()
            .scoped_memory_update(&bot, &body, &stamp, scoped)?;
        if !about_me.is_empty() {
            answer["aboutMe"] = serde_json::json!(about_me);
        }
        Ok(answer)
    })
    .await;
    memory_answer(answered)
}

fn unsupported(what: &str) -> Failure {
    StoreError::new(
        "unsupported",
        501,
        format!("not ported to the Rust backend: {what}"),
    )
    .into()
}

/// `prefer` of memory-forget.ts: one line of About me, for work that the person began in the bot's own conversation.
fn prefer(
    memory: &dyn MemorySource,
    thread: &str,
    teller: &Teller<'_>,
    body: &serde_json::Value,
) -> MemoryAnswer {
    let refused =
        |error: String| Ok(serde_json::json!({ "ok": false, "code": "invalid", "error": error }));
    let Some(text) = learned::preference(body.get("text").and_then(serde_json::Value::as_str))
    else {
        return refused(format!(
            "prefer needs text: the person's preference as one short line, at most {} characters.",
            learned::PREFERENCE_CHARS
        ));
    };
    if memory.automated(teller.bot_id, thread) {
        return refused(
            "Only work one person began with their own words can save their preference: ask them to say it in their own chat with you.".into(),
        );
    }
    if memory.owners_own_ask(teller.bot_id, thread) != Some(true) {
        return Err(unsupported(
            "saving a preference from work that was handed on, or that another person asked for",
        ));
    }
    let mut saved = false;
    memory.with_about_me(&mut |held| {
        saved = learned::save_preference(memory.files(), held, teller, &text)?;
        Ok(())
    })?;
    let preference = if saved { "saved" } else { "known" };
    Ok(serde_json::json!({ "ok": true, "preference": preference }))
}

/// `POST /api/internal/memory/log`.
async fn memory_log(harness: &Harness, capability: &Capability, body: Body) -> Response {
    let (memory, body) =
        match memory_request(harness, capability, body, "/api/internal/memory/log").await {
            Ok(found) => found,
            Err(refused) => return *refused,
        };
    let (bot, thread) = (capability.bot_id.clone(), capability.thread_id.clone());
    let text = body.get("text").and_then(Json::as_str).map(str::to_owned);
    let answered = tokio::task::spawn_blocking(move || {
        let source = memory.source_label(&bot, &thread);
        memory
            .files()
            .append_log(&bot, text.as_deref(), &source, local_now())
    })
    .await;
    memory_answer(answered)
}

async fn save_tool_result(harness: &Harness, capability: &Capability, body: Body) -> Response {
    let body = match read_body(body).await {
        Ok(body) => body,
        Err((status, message)) => return error(status, message),
    };
    if !harness.capabilities.is_active(capability) {
        return error(StatusCode::UNAUTHORIZED, TURN_ENDED_REFUSAL);
    }
    if let Some(refusal) = body_identity_refusal(&body, capability) {
        return error(StatusCode::FORBIDDEN, refusal);
    }
    let truncated = match body.get("truncated") {
        None => Some(false),
        Some(Json::Bool(flag)) => Some(*flag),
        Some(_) => None,
    };
    let text = body
        .get("text")
        .and_then(Json::as_str)
        .filter(|text| !text.is_empty() && text.encode_utf16().count() <= MAX_UNITS);
    let (Some(text), Some(truncated), Json::Object(_)) = (text, truncated, &body) else {
        return error(
            StatusCode::BAD_REQUEST,
            "Expected bounded text and an optional truncated boolean.",
        );
    };
    let saved =
        harness
            .tool_results
            .save(&capability.bot_id, &capability.thread_id, text, truncated);
    json(
        StatusCode::CREATED,
        &Json::Object(vec![
            ("id".into(), Json::String(saved.id)),
            ("length".into(), number(saved.length)),
            ("truncated".into(), Json::Bool(saved.truncated)),
            ("expiresAt".into(), number(saved.expires_at as usize)),
        ]),
    )
}

fn read_tool_result(
    harness: &Harness,
    capability: &Capability,
    query: &[(String, String)],
) -> Response {
    let first = |key: &str| {
        query
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    };
    let id = first("id").unwrap_or_default();
    let offset = js_safe_integer(first("offset").unwrap_or("0"));
    let well_formed = id.len() == 38
        && id.starts_with("r-")
        && id[2..]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte) || byte == b'-');
    let (true, Some(offset)) = (well_formed, offset) else {
        return error(
            StatusCode::BAD_REQUEST,
            "Expected a saved result id and a non-negative integer offset.",
        );
    };
    match harness
        .tool_results
        .read(&capability.bot_id, &capability.thread_id, id, offset)
    {
        Some(page) => json(
            StatusCode::OK,
            &Json::Object(vec![
                ("id".into(), Json::String(page.id)),
                ("text".into(), Json::String(page.text)),
                ("offset".into(), number(page.offset)),
                ("nextOffset".into(), number(page.next_offset)),
                ("length".into(), number(page.length)),
                ("truncated".into(), Json::Bool(page.truncated)),
                ("expiresAt".into(), number(page.expires_at as usize)),
            ]),
        ),
        None => error(StatusCode::NOT_FOUND, SAVED_RESULT_UNAVAILABLE),
    }
}

/// `Number(text)` when it is a non-negative safe integer.
fn js_safe_integer(text: &str) -> Option<usize> {
    let value = crate::js_data::number(text);
    (value >= 0.0 && value.fract() == 0.0 && value <= 9_007_199_254_740_991.0)
        .then_some(value as usize)
}

async fn coordinate_bots(harness: &Harness, capability: &Capability, body: Body) -> Response {
    let body = match read_body(body).await {
        Ok(body) => body,
        Err((status, message)) => return error(status, message),
    };
    if !harness.capabilities.is_active(capability) {
        return error(StatusCode::UNAUTHORIZED, TURN_ENDED_REFUSAL);
    }
    if let Some(refusal) = body_identity_refusal(&body, capability) {
        return error(StatusCode::FORBIDDEN, refusal);
    }
    let Some(handoffs) = harness.handoffs.clone() else {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "not ported to the Rust backend: POST /api/internal/coordinate-bots",
        );
    };
    let value: serde_json::Value = serde_json::to_value(&body).unwrap_or_default();
    let call = match super::coordinate::route_call(&value) {
        Ok(call) => call,
        Err(words) => return error(StatusCode::BAD_REQUEST, &words),
    };
    let calling = Calling::of(capability);
    let mut call = call;
    let staged = if call.files.is_empty() {
        None
    } else {
        match handoffs.stage_files(&calling, &call).await {
            Ok(staged) => {
                call.passed = staged.files.clone();
                Some(staged)
            }
            Err((status, answer)) => {
                return (
                    StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                    [(header::CONTENT_TYPE, "application/json")],
                    answer.to_string(),
                )
                    .into_response();
            }
        }
    };
    let Some(roster) = harness.roster.as_ref().and_then(|source| source.roster()) else {
        if let Some(staged) = staged {
            handoffs
                .settle_files(&calling, staged, (503, serde_json::json!({})))
                .await;
        }
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The team could not be read, so nothing was sent",
        );
    };
    let (status, answer) = match super::handoff::admit(handoffs.as_ref(), &roster, &calling, &call)
    {
        Ok(targets) => handoffs.coordinate(calling.clone(), call, targets).await,
        Err(refused) => refused,
    };
    let (status, answer) = match staged {
        Some(staged) => {
            handoffs
                .settle_files(&calling, staged, (status, answer))
                .await
        }
        None => (status, answer),
    };
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        [(header::CONTENT_TYPE, "application/json")],
        answer.to_string(),
    )
        .into_response()
}

async fn assignment_status(
    harness: &Harness,
    capability: &Capability,
    query: &[(String, String)],
) -> Response {
    if !harness.capabilities.is_active(capability) {
        return error(StatusCode::UNAUTHORIZED, TURN_ENDED_REFUSAL);
    }
    let Some(handoffs) = harness.handoffs.clone() else {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "not ported to the Rust backend: GET /api/internal/assignment-status",
        );
    };
    let first = |key: &str| {
        query
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    };
    let id = first("id").map_or("", super::roster::js_trim).to_owned();
    let wait_ms = first("wait_ms")
        .map_or(0.0, crate::js_data::number)
        .clamp(0.0, 240_000.0);
    let wait_ms = if wait_ms.is_nan() { 0 } else { wait_ms as u64 };
    let calling = Calling::of(capability);
    let active = || harness.capabilities.is_active(capability);
    let (status, answer) = handoffs
        .assignment_status(calling, id, wait_ms, &active)
        .await;
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        [(header::CONTENT_TYPE, "application/json")],
        answer.to_string(),
    )
        .into_response()
}

async fn data_mcp(harness: &Harness, capability: &Capability, body: Body) -> Response {
    let body = match read_body(body).await {
        Ok(body) => body,
        Err((status, message)) => return error(status, message),
    };
    if !harness.capabilities.is_active(capability) {
        return error(StatusCode::UNAUTHORIZED, TURN_ENDED_REFUSAL);
    }
    if let Some(refusal) = body_identity_refusal(&body, capability) {
        return error(StatusCode::FORBIDDEN, refusal);
    }
    if body.get("method").and_then(Json::as_str) == Some("tools/list") {
        let data = &catalog().data;
        let result = Json::Object(vec![
            ("tools".to_owned(), Json::Array(data.tools.clone())),
            (
                "instructions".to_owned(),
                Json::String(data.instructions.clone()),
            ),
        ]);
        return json(
            StatusCode::OK,
            &Json::Object(vec![("result".to_owned(), result)]),
        );
    }
    #[cfg(feature = "data")]
    if let Some(data) = &harness.data {
        let request: serde_json::Value = serde_json::to_value(&body).unwrap_or_default();
        let capabilities = harness.capabilities.clone();
        let turn = capability.clone();
        let is_active: Arc<dyn Fn() -> bool + Send + Sync> =
            Arc::new(move || capabilities.is_active(&turn));
        let scope = if request["params"]["name"] == "data_load"
            && let Some(file) = &harness.data_file
            && let Some(source) = request["params"]["arguments"]["source"].as_str()
        {
            let (file, turn, source) = (file.clone(), capability.clone(), source.to_owned());
            tokio::task::spawn_blocking(move || file(&turn, &source))
                .await
                .ok()
                .flatten()
        } else {
            None
        };
        return match data
            .call_showing(&capability.bot_id, &request, is_active, scope)
            .await
        {
            Ok((result, card)) => {
                if let (Some(card), Some(shown)) = (card, &harness.data_shown) {
                    let (shown, turn) = (shown.clone(), capability.clone());
                    let _ = tokio::task::spawn_blocking(move || shown(&turn, &card)).await;
                }
                let text = serde_json::to_string(&serde_json::json!({ "result": result }))
                    .unwrap_or_default();
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    text,
                )
                    .into_response()
            }
            Err(crate::data::tools::RpcRefusal::TurnEnded) => {
                error(StatusCode::UNAUTHORIZED, TURN_ENDED_REFUSAL)
            }
            Err(crate::data::tools::RpcRefusal::BadRequest(message)) => {
                error(StatusCode::BAD_REQUEST, message)
            }
            Err(crate::data::tools::RpcRefusal::Unavailable(message)) => error(
                StatusCode::SERVICE_UNAVAILABLE,
                &format!("Data tools are unavailable: {message}"),
            ),
        };
    }
    error(StatusCode::SERVICE_UNAVAILABLE, DATA_NOT_PORTED)
}

async fn hook_event(
    harness: &Harness,
    capability: &Capability,
    authorization: Option<&[u8]>,
    body: Body,
) -> Response {
    let body = match read_body(body).await {
        Ok(body) => body,
        Err((status, message)) => return error(status, message),
    };
    let turn_ended = !harness.capabilities.is_active(capability);
    if turn_ended
        && harness
            .capabilities
            .ended_turn_hooks(authorization)
            .is_none()
    {
        return error(StatusCode::UNAUTHORIZED, TURN_ENDED_REFUSAL);
    }
    if let Some(refusal) = body_identity_refusal(&body, capability) {
        return error(StatusCode::FORBIDDEN, refusal);
    }
    match hook::ingest(&body, turn_ended) {
        Ok(answer) => json(StatusCode::OK, &answer),
        Err(hook::WritesState(what)) => error(
            StatusCode::NOT_IMPLEMENTED,
            &format!("this hook writes {what}, which the Rust backend has not ported"),
        ),
    }
}

/// `URLSearchParams` pairs: `+` is a space and percent escapes decode as UTF-8, lossily.
fn url_pairs(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (decode(key), decode(value))
        })
        .collect()
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => out.push(b' '),
            b'%' if index + 2 < bytes.len()
                && hex(bytes[index + 1]).is_some()
                && hex(bytes[index + 2]).is_some() =>
            {
                out.push(
                    hex(bytes[index + 1]).unwrap_or(0) * 16 + hex(bytes[index + 2]).unwrap_or(0),
                );
                index += 2;
            }
            byte => out.push(byte),
        }
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    (byte as char).to_digit(16).map(|digit| digit as u8)
}

/// A bot's call over its own threads, checked in pinned Node's order: the conversation, then the body, then the turn.
async fn thread_call(
    harness: &Harness,
    capability: &Capability,
    threads: Arc<dyn ThreadSource>,
    call: ThreadCall,
    body: Body,
) -> Response {
    let calling = Calling::of(capability);
    let reply = |(status, answer): (u16, serde_json::Value)| {
        (
            StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            [(header::CONTENT_TYPE, "application/json")],
            answer.to_string(),
        )
            .into_response()
    };
    if let Some(refused) = threads.refusal(&calling, &call) {
        return reply(refused);
    }
    let body = if call.writes() {
        let body = match read_body(body).await {
            Ok(body) => body,
            Err((status, message)) => return error(status, message),
        };
        if !harness.capabilities.is_active(capability) {
            return error(StatusCode::UNAUTHORIZED, TURN_ENDED_REFUSAL);
        }
        if let Some(refusal) = body_identity_refusal(&body, capability) {
            return error(StatusCode::FORBIDDEN, refusal);
        }
        serde_json::to_value(&body).unwrap_or_default()
    } else {
        serde_json::Value::Null
    };
    reply(threads.answer(calling, call, body).await)
}

/// Runs a call that stores files and counts them even when its caller hangs up, as a stopped turn's does.
async fn to_the_end(call: impl Future<Output = Response> + Send + 'static) -> Response {
    tokio::spawn(call).await.unwrap_or_else(|_| {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The call could not be finished",
        )
    })
}

/// `POST /api/internal/attach-file`: a file the bot made, copied into the store and shown in its conversation.
async fn attach_file(harness: &Harness, capability: &Capability, body: Body) -> Response {
    let body = match read_body(body).await {
        Ok(body) => body,
        Err((status, message)) => return error(status, message),
    };
    if !harness.capabilities.is_active(capability) {
        return error(StatusCode::UNAUTHORIZED, TURN_ENDED_REFUSAL);
    }
    if let Some(refusal) = body_identity_refusal(&body, capability) {
        return error(StatusCode::FORBIDDEN, refusal);
    }
    let Some(attach) = harness.attach.clone() else {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "not ported to the Rust backend: POST /api/internal/attach-file",
        );
    };
    let path = match body.get("path") {
        Some(Json::String(text)) => text.clone(),
        _ => String::new(),
    };
    let name = match body.get("name") {
        Some(Json::String(text)) => Some(text.clone()),
        _ => None,
    };
    let calling = Calling::of(capability);
    let active = || harness.capabilities.is_active(capability);
    let (status, answer) = attach.attach(calling, path, name, &active).await;
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        [(header::CONTENT_TYPE, "application/json")],
        answer.to_string(),
    )
        .into_response()
}
