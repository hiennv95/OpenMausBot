use std::collections::BTreeMap;
use std::fmt;

use serde::Serialize;
use sha2::{Digest, Sha256};

mod environment;
mod js;
mod ordered;
#[cfg(unix)]
mod probe;
pub use probe::{
    ExecutableIdentity, auth_status, executable_identity, parse_version, version_line,
};
#[cfg(unix)]
mod provider;
mod records;
mod sdk;
#[cfg(unix)]
mod settings;
mod tools;

#[cfg(unix)]
pub use environment::{strip_credentials, strip_names, strip_workspace_credentials};
pub use ordered::Entries;
#[cfg(unix)]
pub use provider::{ClaudeCliUnavailable, resolve_claude_instance, resolve_cli, selected_instance};
pub use records::{
    ApprovalMode, BotRecord, ModelSelection, ThreadRecord, TurnFolder, asks_for_everything,
    model_selection, resume_cursor,
};
pub use tools::DenyEntry;

/// Whether pinned Node would try to run engines inside the Bot Box, which this backend cannot.
#[cfg(unix)]
pub fn bot_box_requested(env: &Entries<String>) -> bool {
    let value = |name| env.get(name).map(String::as_str).unwrap_or_default();
    let cloud = matches!(value("OMB_CLOUD_ROLE"), "home" | "team");
    let server_image = value("OMB_SERVER_IMAGE") == "1" || value("OMB_IMAGE") == "server";
    let podman = value("container") == "podman" || !value("OMB_PODMAN_SERVICE").is_empty();
    match value("OMB_BOT_BOX").trim().to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => false,
        "1" | "on" | "bwrap" | "true" | "yes" | "required" => true,
        _ => cloud || (server_image && !podman),
    }
}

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
    pub backend_executable: String,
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
    pub allow_resume: bool,
    pub has_prior_user_message: bool,
    pub integrations: Integrations,
    pub user_skills_dir: Option<String>,
    /// `ENABLE_TOOL_SEARCH` from the first settings file `claudeToolSearchSetting` finds it in.
    pub tool_search_setting: Option<String>,
    /// Every entry of the deny lists in the settings files `settingsDenyFiles` names for the turn's folder.
    pub settings_deny: Vec<DenyEntry>,
    pub disabled_native_skills: Vec<String>,
}

impl TurnContext {
    pub fn with_workspace_prompt(
        mut self,
        workspace: &super::prompt::PromptWorkspace,
        input: &super::prompt::TurnInput<'_>,
        thread: &ThreadRecord,
        instance: &ClaudeInstance,
    ) -> Result<Self, super::prompt::PromptError> {
        if input.thread_id != thread.thread_id {
            return Err(super::prompt::PromptError::Unsupported(
                "a mismatched turn thread",
            ));
        }
        if let Some(cwd) = input.cwd {
            self.cwd = cwd
                .to_str()
                .ok_or(super::prompt::PromptError::Unsupported(
                    "a non-UTF-8 turn folder",
                ))?
                .to_owned();
        }
        let prompt = super::prompt::build_for_claude(
            workspace,
            input,
            thread,
            &instance.instance_id,
            self.allow_resume,
        )?;
        self.system = SystemPrompt::Split {
            stable: prompt.stable,
            volatile: prompt.volatile,
        };
        self.text = prompt.text;
        self.allow_resume = prompt.allow_resume;
        self.has_prior_user_message = input.history.has_prior_user_message();
        Ok(self)
    }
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
    instance_id: String,
    session: Session,
    model: Option<String>,
    effort: Option<Effort>,
    approval: ApprovalMode,
    rewound: bool,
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
        let (fresh, external_context) =
            thread.replay_reasons(&instance.instance_id, context.has_prior_user_message);
        let cursor = if context.allow_resume && !thread.rewound && !fresh && !external_context {
            records::resume_cursor(thread, &instance.instance_id)
        } else {
            None
        };
        let session = match cursor {
            Some(cursor) => Session::Resume(identifier("resume cursor", cursor)?),
            None => Session::New(identifier("new session id", new_session_id)?),
        };
        if !context.cwd.starts_with('/') {
            return Err(invalid("cwd", "is not an absolute path"));
        }
        Ok(Self {
            bot_id,
            thread_id,
            instance_id: identifier("instance id", &instance.instance_id)?,
            session,
            model,
            effort,
            approval: records::turn_approval(bot, thread, host.default_approval),
            rewound: thread.rewound,
            context,
        })
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    #[cfg(unix)]
    pub fn persist_confirmed_session(
        &self,
        lease: &crate::workspace_lease::WorkspaceLease,
        session: &str,
    ) -> std::io::Result<()> {
        let expected = match &self.session {
            Session::New(id) | Session::Resume(id) => id,
        };
        if session != expected {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Claude session does not match the turn request",
            ));
        }
        crate::registry::confirm_bot_turn_cursor(
            lease,
            &self.bot_id,
            &self.thread_id,
            &self.instance_id,
            session,
            self.rewound,
        )
    }

    pub fn approval(&self) -> ApprovalMode {
        self.approval
    }

    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }
}

/// A mount's environment carries one of these where the turn's bearer goes; `prepare_launch` swaps in the bearer it mints.
pub const AGENTS_TOKEN_PLACEHOLDER: &str = "@@omb-turn-token:agents@@";
pub const PHONE_TOKEN_PLACEHOLDER: &str = "@@omb-turn-token:phone@@";
pub const DATA_TOKEN_PLACEHOLDER: &str = "@@omb-turn-token:data@@";

#[cfg(unix)]
const MOUNT_TOKEN_PLACEHOLDERS: [(&str, crate::harness_mcp::Kind); 3] = [
    (AGENTS_TOKEN_PLACEHOLDER, crate::harness_mcp::Kind::Agents),
    (PHONE_TOKEN_PLACEHOLDER, crate::harness_mcp::Kind::Phone),
    (DATA_TOKEN_PLACEHOLDER, crate::harness_mcp::Kind::Data),
];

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
    pub expected_session_id: String,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub env: BTreeMap<String, String>,
    pub files: Vec<LaunchFile>,
    /// Where the caller writes the hook bearer token (`0600`, its folder `0700`) before the launch.
    pub hook_token_file: Option<String>,
    pub stdin: Vec<String>,
}

#[cfg(unix)]
pub struct PreparedLaunch<'a> {
    pub invocation: ClaudeInvocation,
    capabilities: &'a crate::harness_mcp::Capabilities,
    request: &'a TurnRequest,
    generation: String,
    _directory: tempfile::TempDir,
    executable: Option<probe::ExecutableIdentity>,
    #[cfg(all(target_os = "macos", feature = "contract-fixture"))]
    fixture_policy: Option<super::isolation::policy::BotPolicy>,
}

#[cfg(unix)]
impl PreparedLaunch<'_> {
    /// The generation of the turn this launch belongs to, as its capabilities carry it.
    pub fn generation(&self) -> &str {
        &self.generation
    }

    /// Constrain a prebuilt fake engine without probing or running a real Claude installation.
    #[cfg(all(target_os = "macos", feature = "contract-fixture"))]
    pub fn isolate_fixture(mut self, policy: super::isolation::policy::BotPolicy) -> Self {
        self.fixture_policy = Some(policy);
        self
    }

    pub fn command(&self) -> std::io::Result<tokio::process::Command> {
        #[cfg(all(target_os = "macos", feature = "contract-fixture"))]
        if let Some(policy) = &self.fixture_policy {
            use super::isolation::{
                self, Engine,
                broker::{Broker, MemoryStore},
                layout::BotLayout,
            };
            use std::{io, path::Path, process::Stdio};
            if self.executable.is_some()
                || self.invocation.program != "/bin/bash"
                || self.request.bot_id != policy.id().as_str()
                || Path::new(&self.request.context.cwd) != policy.workspace()
                || self.invocation.cwd != self.request.context.cwd
                || !policy.may_run()
                || !policy.shares().is_empty()
                || !policy.credentials().is_empty()
                || !policy.network().is_empty()
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "isolated fixture policy mismatch",
                ));
            }
            let engine = Engine {
                program: "/bin/bash".into(),
                runtime: "/bin".into(),
            };
            let layout = BotLayout::prepare(policy)?;
            let broker = Broker::new(MemoryStore::default());
            let launch =
                isolation::launch(policy, &layout, &broker, &engine).map_err(io::Error::other)?;
            let mut command = tokio::process::Command::from(launch.into_command());
            command
                .args(&self.invocation.args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            return Ok(command);
        }
        if let Some(expected) = self.executable
            && probe::identity(std::path::Path::new(&self.invocation.program))? != expected
        {
            return Err(std::io::Error::other(
                "Claude executable changed before launch",
            ));
        }
        Ok(self.invocation.command())
    }

    pub fn persist_confirmed_session(
        &self,
        lease: &crate::workspace_lease::WorkspaceLease,
        session: &str,
    ) -> std::io::Result<()> {
        self.request.persist_confirmed_session(lease, session)
    }
}

#[cfg(unix)]
impl Drop for PreparedLaunch<'_> {
    fn drop(&mut self) {
        self.capabilities
            .end_turn(&self.request.thread_id, &self.generation);
    }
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
    #[serde(skip_serializing_if = "Option::is_none")]
    args: Option<[&'static str; 1]>,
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
    fn for_backend(executable: &str, windows: bool) -> Self {
        let (command, args) = if windows {
            (executable.to_owned(), Some(["claude-hook"]))
        } else {
            (format!("{} claude-hook", shell_quote(executable)), None)
        };
        let hook = HookCommand {
            kind: "command",
            command,
            args,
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
    #[cfg(unix)]
    pub fn write_launch_files(&self, directory: &tempfile::TempDir) -> std::io::Result<()> {
        use std::fs::OpenOptions;
        use std::io::{self, Write};
        use std::os::unix::fs::OpenOptionsExt;
        use std::path::Path;

        for file in &self.files {
            let path = Path::new(&file.path);
            if path.parent() != Some(directory.path()) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Claude launch file must be inside its private directory",
                ));
            }
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(file.mode)
                .open(path)?
                .write_all(file.contents.as_bytes())?;
        }
        Ok(())
    }

    #[cfg(unix)]
    pub async fn discover_and_prepare<'a>(
        request: &'a TurnRequest,
        instance: &ClaudeInstance,
        host: &Host,
        launch: &LaunchIds,
        directory: tempfile::TempDir,
        capabilities: &'a crate::harness_mcp::Capabilities,
    ) -> std::io::Result<PreparedLaunch<'a>> {
        use std::{io, path::Path};

        if bot_box_requested(&host.env) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Claude launch requires Bot Box support",
            ));
        }

        let program = cli_program(&instance.cli).map_err(io::Error::other)?;
        let path = Path::new(&program);
        let env = environment::claude_environment(&host.env, &host.augmented_path)
            .map_err(io::Error::other)?;
        let executable = probe::identity(path)?;
        let flags = CliProbe::read(path, &env).await?;
        if probe::identity(path)? != executable {
            return Err(io::Error::other(
                "Claude executable changed during discovery",
            ));
        }
        if flags.version == CliVersion::Unread {
            return Err(io::Error::other("Claude executable version probe failed"));
        }
        let cwd = request.context.cwd.clone();
        let home = ["HOME", "USERPROFILE"]
            .into_iter()
            .find_map(|key| env.get(key).filter(|value| !value.is_empty()))
            .unwrap_or(&host.home)
            .clone();
        let (settings_may_deny, tool_search_setting) = tokio::task::spawn_blocking(move || {
            let (cwd, home) = (Path::new(&cwd), Path::new(&home));
            (
                settings::may_deny_ask_user(cwd, home),
                settings::tool_search_setting(cwd, home),
            )
        })
        .await?;
        let mut prepared = Self::build_with_settings(
            request,
            instance,
            host,
            &flags,
            launch,
            settings_may_deny,
            tool_search_setting.as_deref(),
        )
        .map_err(io::Error::other)?
        .prepare_launch(directory, capabilities, request)?;
        prepared.executable = Some(executable);
        Ok(prepared)
    }

    #[cfg(unix)]
    fn issue_mount_tokens(
        &mut self,
        capabilities: &crate::harness_mcp::Capabilities,
        request: &TurnRequest,
        generation: &str,
    ) -> std::io::Result<()> {
        for file in &mut self.files {
            for (placeholder, kind) in MOUNT_TOKEN_PLACEHOLDERS {
                if file.contents.contains(placeholder) {
                    let token = capabilities
                        .mint(&request.bot_id, &request.thread_id, generation, kind)
                        .map_err(|_| {
                            std::io::Error::other("could not issue a Claude MCP capability")
                        })?;
                    file.contents = file.contents.replace(placeholder, &token);
                }
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    pub fn prepare_launch<'a>(
        mut self,
        directory: tempfile::TempDir,
        capabilities: &'a crate::harness_mcp::Capabilities,
        request: &'a TurnRequest,
    ) -> std::io::Result<PreparedLaunch<'a>> {
        let expected_session = match &request.session {
            Session::New(id) | Session::Resume(id) => id,
        };
        if &self.expected_session_id != expected_session {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Claude launch session does not match the turn request",
            ));
        }
        let generation = capabilities.begin_turn(&request.thread_id);
        let issued = self.issue_mount_tokens(capabilities, request, &generation);
        if let Err(error) = issued.and_then(|()| self.write_launch_files(&directory)) {
            capabilities.end_turn(&request.thread_id, &generation);
            return Err(error);
        }
        let launch = PreparedLaunch {
            invocation: self,
            capabilities,
            request,
            generation,
            _directory: directory,
            executable: None,
            #[cfg(all(target_os = "macos", feature = "contract-fixture"))]
            fixture_policy: None,
        };
        if let Some(path) = launch.invocation.hook_token_file.clone() {
            capabilities.write_turn_hook_token(
                &request.bot_id,
                &request.thread_id,
                &launch.generation,
                std::path::Path::new(&path),
            )?;
        }
        Ok(launch)
    }

    #[cfg(unix)]
    pub fn command(&self) -> tokio::process::Command {
        use std::process::Stdio;

        let mut command = tokio::process::Command::new(&self.program);
        command
            .args(&self.args)
            .current_dir(&self.cwd)
            .env_clear()
            .envs(&self.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        command
    }

    pub fn startup_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        for frame in &self.stdin {
            bytes.extend_from_slice(frame.as_bytes());
            bytes.push(b'\n');
        }
        bytes
    }

    pub fn build(
        request: &TurnRequest,
        instance: &ClaudeInstance,
        host: &Host,
        probe: &CliProbe,
        launch: &LaunchIds,
    ) -> Result<Self, InvocationError> {
        Self::build_with_settings(request, instance, host, probe, launch, false, None)
    }

    fn build_with_settings(
        request: &TurnRequest,
        instance: &ClaudeInstance,
        host: &Host,
        probe: &CliProbe,
        launch: &LaunchIds,
        settings_may_deny: bool,
        tool_search_setting: Option<&str>,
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

        let ask_user = !settings_may_deny
            && !tools::may_deny_ask_user(
                &instance
                    .disallowed_tools
                    .iter()
                    .cloned()
                    .map(DenyEntry::Rule)
                    .collect::<Vec<_>>(),
            )
            && !tools::may_deny_ask_user(&context.settings_deny);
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
                .or(tool_search_setting)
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
                .map(|_| Hooks::for_backend(&host.backend_executable, cfg!(windows))),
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
            expected_session_id: match &request.session {
                Session::New(id) | Session::Resume(id) => id.clone(),
            },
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

#[cfg(test)]
mod hook_tests {
    use super::Hooks;

    #[test]
    fn windows_hook_passes_the_subcommand_without_shell_quoting() {
        let path = r"C:\Program Files\OpenMausBot\omb-backend.exe";
        let hooks = serde_json::to_value(Hooks::for_backend(path, true)).unwrap();
        assert_eq!(
            hooks["SessionStart"][0]["hooks"][0],
            serde_json::json!({
                "type": "command",
                "command": path,
                "args": ["claude-hook"],
                "timeout": 5
            })
        );
    }
}
