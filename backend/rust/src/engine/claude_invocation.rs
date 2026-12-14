use std::collections::BTreeMap;
use std::fmt;

use serde::Serialize;
use sha2::{Digest, Sha256};

mod environment;
mod js;
mod ordered;
mod records;
mod sdk;
mod tools;

pub use ordered::Entries;
pub use records::{ApprovalMode, BotRecord, ModelSelection, ThreadRecord};
pub use tools::DenyEntry;

pub const CLAUDE_AGENT_SDK_VERSION: &str = "0.3.321";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvocationError {
    Invalid {
        field: &'static str,
        reason: &'static str,
    },
    OtherEngine,
    Unsupported(&'static str),
}

impl fmt::Display for InvocationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid { field, reason } => write!(f, "{field}: {reason}"),
            Self::OtherEngine => {
                f.write_str("the turn's model selection names another engine instance")
            }
            Self::Unsupported(what) => write!(f, "not supported yet: {what}"),
        }
    }
}

impl std::error::Error for InvocationError {}

/// A `claudeAgent` instance from `config.json` `instances`.
#[derive(Debug, Clone)]
pub struct ClaudeInstance {
    pub instance_id: String,
    pub cli: String,
    pub tools: Option<Vec<String>>,
    pub disallowed_tools: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliVersion {
    Unread,
    Unparsed,
    Known([u32; 3]),
}

/// What `claude --version` and `claude --help` reported for the copy of the CLI this turn launches.
#[derive(Debug, Clone, Copy)]
pub struct CliProbe {
    pub version: CliVersion,
    pub help_lists_autocompact: Option<bool>,
}

/// The server process a turn is launched from.
#[derive(Debug, Clone)]
pub struct Host {
    pub data_dir: String,
    pub home: String,
    pub env: Entries<String>,
    pub augmented_path: String,
    pub node: String,
    pub hook_helper: String,
    pub engine_tag: Option<String>,
    pub default_approval: ApprovalMode,
}

#[derive(Debug, Clone)]
pub struct StdioMount {
    pub command: String,
    pub args: Vec<String>,
    pub env: Entries<String>,
}

/// OpenMausBot's own MCP servers and hook endpoint for one turn.
#[derive(Debug, Clone, Default)]
pub struct Integrations {
    pub agents: Option<StdioMount>,
    pub phone: Option<StdioMount>,
    pub browser: Option<StdioMount>,
    pub preload_browser_tools: bool,
    pub data: Option<StdioMount>,
    pub device: Option<StdioMount>,
    pub hook_url: Option<String>,
}

#[derive(Debug, Clone)]
pub enum SystemPrompt {
    Absent,
    Whole(String),
    Split { stable: String, volatile: String },
}

/// What the server works out for a turn before it reaches the driver.
#[derive(Debug, Clone)]
pub struct TurnContext {
    pub cwd: String,
    pub system: SystemPrompt,
    pub text: String,
    pub integrations: Integrations,
    pub user_skills_dir: Option<String>,
    /// `ENABLE_TOOL_SEARCH` from the first settings file `claudeToolSearchSetting` finds it in.
    pub tool_search_setting: Option<String>,
    /// Every entry of the deny lists in the settings files `settingsDenyFiles` names for the turn's folder.
    pub settings_deny: Vec<DenyEntry>,
    pub disabled_native_skills: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Session {
    New(String),
    Resume(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Effort {
    fn parse(effort: &str) -> Option<Self> {
        match effort {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" => Some(Self::Xhigh),
            "max" => Some(Self::Max),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}

/// One plain turn on a Claude instance, checked against the records it comes from.
#[derive(Debug, Clone)]
pub struct TurnRequest {
    bot_id: String,
    thread_id: String,
    session: Session,
    model: Option<String>,
    effort: Option<Effort>,
    approval: ApprovalMode,
    context: TurnContext,
}

fn invalid(field: &'static str, reason: &'static str) -> InvocationError {
    InvocationError::Invalid { field, reason }
}

fn identifier(field: &'static str, value: &str) -> Result<String, InvocationError> {
    if value.is_empty() {
        return Err(invalid(field, "is empty"));
    }
    if value.contains('\0') {
        return Err(invalid(field, "contains NUL"));
    }
    Ok(value.to_owned())
}

impl TurnRequest {
    pub fn from_records(
        instance: &ClaudeInstance,
        host: &Host,
        bot: &BotRecord,
        thread: &ThreadRecord,
        context: TurnContext,
        new_session_id: &str,
    ) -> Result<Self, InvocationError> {
        let bot_id = identifier("bot id", &bot.id)?;
        let thread_id = identifier("thread id", &thread.thread_id)?;
        let selection = records::model_selection(bot, thread)
            .map_err(|reason| invalid("modelSelection", reason))?;
        if selection
            .as_ref()
            .is_some_and(|selection| selection.instance_id != instance.instance_id)
        {
            return Err(InvocationError::OtherEngine);
        }
        let model = selection
            .as_ref()
            .map(|selection| selection.model.clone())
            .filter(|model| !model.is_empty());
        if model.as_deref().is_some_and(|model| model.contains("::")) {
            return Err(InvocationError::Unsupported(
                "a model served through a local inject",
            ));
        }
        let effort = match selection
            .as_ref()
            .and_then(|selection| selection.effort.as_deref())
        {
            None | Some("") => None,
            Some(effort) => Some(
                Effort::parse(effort)
                    .ok_or_else(|| invalid("effort", "is not a Claude effort level"))?,
            ),
        };
        let session = match records::resume_cursor(thread, &instance.instance_id) {
            Some(cursor) => Session::Resume(identifier("resume cursor", cursor)?),
            None => Session::New(identifier("new session id", new_session_id)?),
        };
        if !context.cwd.starts_with('/') {
            return Err(invalid("cwd", "is not an absolute path"));
        }
        Ok(Self {
            bot_id,
            thread_id,
            session,
            model,
            effort,
            approval: records::turn_approval(bot, thread, host.default_approval),
            context,
        })
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    pub fn approval(&self) -> ApprovalMode {
        self.approval
    }

    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }
}

/// Paths and ids the caller makes for one launch: a new private `0700` folder and the initialize request's id.
#[derive(Debug, Clone)]
pub struct LaunchIds {
    pub private_dir: String,
    pub request_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchFile {
    pub path: String,
    pub mode: u32,
    pub contents: String,
}

/// The process to start for a turn, the files it reads at start, and the lines to write to its stdin in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeInvocation {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub env: BTreeMap<String, String>,
    pub files: Vec<LaunchFile>,
    /// Where the caller writes the hook bearer token (`0600`, its folder `0700`) before the launch.
    pub hook_token_file: Option<String>,
    pub stdin: Vec<String>,
}

const FLOOR_STRICT_MCP_CONFIG: [u32; 3] = [1, 0, 60];
const FLOOR_SETTING_SOURCES: [u32; 3] = [1, 0, 122];
const FLOOR_SYSTEM_PROMPT_SNAPSHOT: [u32; 3] = [2, 1, 267];
const FLOOR_REPLAY_USER_MESSAGES: [u32; 3] = [2, 1, 282];

const VOLATILE_LAUNCH_NOTE: &str = "This part of your instructions changes from turn to turn, so it arrives here instead of in the system prompt. It replaces any earlier copy:";

/// Claude Code 2.1.337's bundled skills, listed by name only in a bot turn.
const BUNDLED_SKILL_LISTING: [(&str, &str); 13] = [
    ("claude-api", "name-only"),
    ("claude-approvals", "name-only"),
    ("code-review", "name-only"),
    ("dataviz", "name-only"),
    ("fewer-permission-prompts", "name-only"),
    ("init", "name-only"),
    ("keybindings-help", "name-only"),
    ("plugin-authoring", "name-only"),
    ("run", "name-only"),
    ("security-review", "name-only"),
    ("simplify", "name-only"),
    ("update-config", "name-only"),
    ("workflow-authoring", "off"),
];

fn join(base: &str, parts: &[&str]) -> String {
    let mut path = base.to_owned();
    for part in parts {
        if !path.ends_with('/') {
            path.push('/');
        }
        path.push_str(part);
    }
    path
}

/// A path `path.join` leaves as it is, so joining onto it matches Node's.
fn normalized_absolute(field: &'static str, path: &str) -> Result<(), InvocationError> {
    let segments_ok = path
        .split('/')
        .skip(1)
        .all(|segment| !matches!(segment, "." | ".."));
    if !path.starts_with('/')
        || path.contains("//")
        || (path.len() > 1 && path.ends_with('/'))
        || !segments_ok
    {
        return Err(invalid(field, "is not a normalized absolute path"));
    }
    Ok(())
}

fn cli_program(cli: &str) -> Result<String, InvocationError> {
    if cli.is_empty()
        || cli
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\'))
    {
        return Err(InvocationError::Unsupported(
            "a CLI command line with arguments or quoting",
        ));
    }
    Ok(cli.to_owned())
}

fn shell_quote(path: &str) -> String {
    format!("'{}'", path.replace('\'', "'\\''"))
}

fn hook_token_file(data_dir: &str, bot_id: &str, thread_id: &str) -> String {
    let digest = Sha256::digest(format!("{bot_id}\0{thread_id}").as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    join(data_dir, &["hook-tokens", &hex[..24], "token"])
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Mount<'a> {
    command: &'a str,
    args: &'a [String],
    env: Entries<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    always_load: Option<bool>,
}

impl<'a> Mount<'a> {
    fn of(mount: &'a StdioMount) -> Self {
        Self {
            command: &mount.command,
            args: &mount.args,
            env: mount.env.clone(),
            always_load: None,
        }
    }
}

#[derive(Serialize)]
struct McpConfig<'a> {
    #[serde(rename = "mcpServers")]
    mcp_servers: Entries<Mount<'a>>,
}

#[derive(Serialize, Clone)]
struct HookCommand {
    #[serde(rename = "type")]
    kind: &'static str,
    command: String,
    timeout: u32,
    #[serde(rename = "async", skip_serializing_if = "Option::is_none")]
    run_async: Option<bool>,
}

#[derive(Serialize)]
struct HookMatcher {
    matcher: &'static str,
    hooks: [HookCommand; 1],
}

#[derive(Serialize)]
struct Hooks {
    #[serde(rename = "PostToolUse")]
    post_tool_use: [HookMatcher; 1],
    #[serde(rename = "PostToolUseFailure")]
    post_tool_use_failure: [HookMatcher; 1],
    #[serde(rename = "PreCompact")]
    pre_compact: [HookMatcher; 1],
    #[serde(rename = "SessionStart")]
    session_start: [HookMatcher; 1],
}

impl Hooks {
    fn for_helper(node: &str, helper: &str) -> Self {
        let hook = HookCommand {
            kind: "command",
            command: format!("{} {}", shell_quote(node), shell_quote(helper)),
            timeout: 5,
            run_async: None,
        };
        let on = |matcher, hook: &HookCommand| {
            [HookMatcher {
                matcher,
                hooks: [hook.clone()],
            }]
        };
        Self {
            post_tool_use: on(
                "",
                &HookCommand {
                    timeout: 60,
                    run_async: Some(true),
                    ..hook.clone()
                },
            ),
            post_tool_use_failure: on("Bash", &hook),
            pre_compact: on("", &hook),
            session_start: on("compact", &hook),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    env: Entries<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    claude_md_excludes: Option<[String; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    skill_overrides: Option<Entries<&'static str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hooks: Option<Hooks>,
}

fn to_json<T: Serialize>(value: &T) -> Result<String, InvocationError> {
    serde_json::to_string(value)
        .map_err(|_| InvocationError::Unsupported("a launch file that does not serialize as JSON"))
}

fn with_volatile_note(text: &str, volatile: &str) -> String {
    let note = format!(
        "<system-reminder>\n{VOLATILE_LAUNCH_NOTE}\n\n{}\n</system-reminder>",
        js::trim(volatile)
    );
    if text.is_empty() {
        note
    } else {
        format!("{note}\n\n{text}")
    }
}

fn permission_mode(approval: ApprovalMode) -> &'static str {
    match approval {
        ApprovalMode::Full => "bypassPermissions",
        ApprovalMode::Auto => "auto",
        ApprovalMode::Edits => "acceptEdits",
        ApprovalMode::Ask | ApprovalMode::Custom => "default",
    }
}

fn spawnable(field: &'static str, value: &str) -> Result<(), InvocationError> {
    if value.contains('\0') {
        Err(invalid(field, "contains NUL"))
    } else {
        Ok(())
    }
}

impl ClaudeInvocation {
    pub fn build(
        request: &TurnRequest,
        instance: &ClaudeInstance,
        host: &Host,
        probe: &CliProbe,
        launch: &LaunchIds,
    ) -> Result<Self, InvocationError> {
        if cfg!(windows) {
            return Err(InvocationError::Unsupported(
                "Windows command lines and hook commands",
            ));
        }
        let program = cli_program(&instance.cli)?;
        normalized_absolute("data dir", &host.data_dir)?;
        normalized_absolute("home", &host.home)?;
        normalized_absolute("private dir", &launch.private_dir)?;
        if host
            .env
            .get("OMB_OWN_MCP_HTTP")
            .is_some_and(|value| value == "1")
        {
            return Err(InvocationError::Unsupported(
                "OpenMausBot's own MCP servers over HTTP",
            ));
        }
        let context = &request.context;
        let integrations = &context.integrations;

        let mut env = environment::claude_environment(&host.env, &host.augmented_path)?;
        let isolated = env
            .get("OMB_CLAUDE_INHERIT_USER_CONFIG")
            .is_none_or(|value| value != "1");
        let version = match probe.version {
            CliVersion::Known(version) => Some(version),
            CliVersion::Unread | CliVersion::Unparsed => None,
        };
        let supports = |floor: [u32; 3]| version.is_none_or(|version| version >= floor);
        let project_settings_only = isolated && supports(FLOOR_SETTING_SOURCES);
        if project_settings_only
            && host
                .env
                .get("OMB_CLAUDE_USER_HOOKS")
                .is_some_and(|value| value == "1")
        {
            return Err(InvocationError::Unsupported(
                "the person's own Claude Code hooks",
            ));
        }
        let strict_mcp_config = isolated && supports(FLOOR_STRICT_MCP_CONFIG);
        let refreshes_recorded_prompt =
            probe.version != CliVersion::Unread && supports(FLOOR_SYSTEM_PROMPT_SNAPSHOT);

        let ask_user = !tools::may_deny_ask_user(
            &instance
                .disallowed_tools
                .iter()
                .cloned()
                .map(DenyEntry::Rule)
                .collect::<Vec<_>>(),
        ) && !tools::may_deny_ask_user(&context.settings_deny);
        let unusable: &[&str] = if !isolated || instance.tools.is_some() {
            &[]
        } else if ask_user {
            &[
                tools::BUILT_INS_NO_BOT_CAN_USE[0],
                tools::BUILT_INS_NO_BOT_CAN_USE[1],
                tools::BUILT_INS_NO_BOT_CAN_USE[2],
                tools::BUILT_INS_NO_BOT_CAN_USE[3],
                tools::BUILT_INS_ASK_USER_REPLACES[0],
            ]
        } else {
            &tools::BUILT_INS_NO_BOT_CAN_USE
        };
        let disallowed: Vec<String> = instance
            .disallowed_tools
            .iter()
            .cloned()
            .chain(unusable.iter().map(|tool| (*tool).to_owned()))
            .chain(
                context
                    .disabled_native_skills
                    .iter()
                    .map(|skill| format!("Skill({skill})")),
            )
            .collect();
        let additional_directories: Vec<String> = context
            .user_skills_dir
            .iter()
            .filter(|dir| isolated && !dir.is_empty())
            .cloned()
            .collect();
        let compact_window = tools::autocompact_window(
            env.get("OMB_CLAUDE_AUTOCOMPACT").map(String::as_str),
            request.model.as_deref(),
        );
        let passed_autocompact =
            compact_window.is_some() && probe.help_lists_autocompact == Some(true);
        let launch_system = match &context.system {
            SystemPrompt::Absent => None,
            SystemPrompt::Whole(system) | SystemPrompt::Split { stable: system, .. } => {
                Some(system.as_str()).filter(|system| !system.is_empty())
            }
        };
        let first_message = match &context.system {
            SystemPrompt::Split { volatile, .. } if !js::trim(volatile).is_empty() => {
                with_volatile_note(&context.text, volatile)
            }
            _ => context.text.clone(),
        };

        let tool_search = tools::tool_search_value(
            context
                .tool_search_setting
                .as_deref()
                .or(env.get("ENABLE_TOOL_SEARCH").map(String::as_str)),
        );
        let mut mcp_servers: Entries<Mount> = Entries::default();
        let mut allowed: Vec<String> = Vec::new();
        if let Some(agents) = &integrations.agents {
            let mut mount = Mount::of(agents);
            if tools::tool_search_on(&tool_search) {
                mount.env.set("OMB_AGENTS_DEFER_TOOLS", "1".to_owned());
            }
            mount.always_load = Some(true);
            mcp_servers.set("agents", mount);
            allowed.push("mcp__agents".to_owned());
        }
        if let Some(phone) = &integrations.phone {
            mcp_servers.set("phone", Mount::of(phone));
            allowed.push("mcp__phone".to_owned());
        }
        if let Some(browser) = &integrations.browser {
            let mut mount = Mount::of(browser);
            if integrations.preload_browser_tools {
                mount.always_load = Some(true);
            }
            mcp_servers.set("browser", mount);
            allowed.push("mcp__browser".to_owned());
        }
        for (name, mount) in [
            ("data", &integrations.data),
            ("device", &integrations.device),
        ] {
            if let Some(mount) = mount {
                mcp_servers.set(name, Mount::of(mount));
                allowed.push(format!("mcp__{name}"));
            }
        }
        allowed.push(format!("mcp__{}", sdk::ASK_SERVER));

        let hook_token_file = integrations.hook_url.as_ref().map(|url| {
            let file = hook_token_file(&host.data_dir, &request.bot_id, &request.thread_id);
            env.set("OMB_HOOK_URL", url.clone());
            env.set("OMB_HOOK_TOKEN_FILE", file.clone());
            file
        });
        env.set("CLAUDE_CODE_DISABLE_CRON", "1".to_owned());
        env.set("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1".to_owned());

        let mut own_env: Entries<String> = Entries::default();
        own_env.set("ENABLE_TOOL_SEARCH", tool_search);
        if isolated {
            own_env.set("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1".to_owned());
        }
        let settings = Settings {
            env: own_env,
            claude_md_excludes: isolated.then(|| {
                [
                    join(&host.home, &[".claude", "CLAUDE.md"]),
                    join(&host.home, &[".claude", "rules", "**"]),
                ]
            }),
            skill_overrides: isolated.then(|| BUNDLED_SKILL_LISTING.into_iter().collect()),
            hooks: integrations
                .hook_url
                .as_ref()
                .map(|_| Hooks::for_helper(&host.node, &host.hook_helper)),
        };
        let settings_path = join(&launch.private_dir, &["settings.json"]);
        let mut files = vec![LaunchFile {
            path: settings_path.clone(),
            mode: 0o600,
            contents: to_json(&settings)?,
        }];
        let mcp_config_path =
            (!mcp_servers.is_empty()).then(|| join(&launch.private_dir, &["mcp.json"]));
        if let Some(path) = &mcp_config_path {
            files.push(LaunchFile {
                path: path.clone(),
                mode: 0o600,
                contents: to_json(&McpConfig { mcp_servers })?,
            });
            env.set(
                "OMB_MCP_CLOCK_DIR",
                join(&launch.private_dir, &["mcp-clock"]),
            );
        }

        let replays_user_messages =
            version.is_none_or(|version| version >= FLOOR_REPLAY_USER_MESSAGES);
        let mut extra_args: Vec<(&'static str, Option<&str>)> = Vec::new();
        if replays_user_messages {
            extra_args.push(("replay-user-messages", None));
        }
        if passed_autocompact {
            extra_args.push(("autocompact", compact_window.as_deref()));
        }
        if let Some(path) = &mcp_config_path {
            extra_args.push(("mcp-config", Some(path)));
        }
        extra_args.push(("settings", Some(&settings_path)));
        let (resume, session_id) = match &request.session {
            Session::New(id) => (None, Some(id.as_str())),
            Session::Resume(id) => (Some(id.as_str()), None),
        };
        let permission_mode = permission_mode(request.approval);
        let args = sdk::argv(&sdk::QueryOptions {
            effort: request.effort.map(Effort::as_str),
            model: request.model.as_deref(),
            resume,
            allowed_tools: &allowed,
            disallowed_tools: &disallowed,
            tools: instance.tools.as_deref(),
            project_settings_only,
            strict_mcp_config,
            permission_mode,
            allow_dangerously_skip_permissions: permission_mode == "bypassPermissions",
            additional_directories: &additional_directories,
            session_id,
            extra_args,
        });

        environment::with_sdk_environment(&mut env);
        if let Some(tag) = &host.engine_tag {
            env.set("OMB_ENGINE_TAG", tag.clone());
        }

        let stdin = vec![
            sdk::initialize_frame(&sdk::InitializeOptions {
                request_id: &launch.request_id,
                append_system_prompt: launch_system,
                system_prompt_snapshot: refreshes_recorded_prompt.then_some(false),
                new_session: matches!(request.session, Session::New(_)),
            })?,
            sdk::user_frame(&first_message)?,
        ];

        spawnable("program", &program)?;
        spawnable("cwd", &context.cwd)?;
        for arg in &args {
            spawnable("argument", arg)?;
        }
        for (key, value) in env.iter() {
            if key.is_empty() || key.contains('=') {
                return Err(invalid(
                    "environment",
                    "has a name that is empty or holds `=`",
                ));
            }
            spawnable("environment", key)?;
            spawnable("environment", value)?;
        }
        Ok(Self {
            program,
            args,
            cwd: context.cwd.clone(),
            env: env
                .iter()
                .map(|(key, value)| (key.to_owned(), value.clone()))
                .collect(),
            files,
            hook_token_file,
            stdin,
        })
    }
}
