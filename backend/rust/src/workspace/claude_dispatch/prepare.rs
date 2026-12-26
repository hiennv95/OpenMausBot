use crate::workspace::{
    folder, provider_settings, turn_target::TurnTarget, turn_text::TurnText,
    writable::ConversationWrites,
};
use omb_backend::{
    acp, chat_api,
    engine::{
        claude_invocation::{
            ApprovalMode, BotRecord, ClaudeInstance, DATA_TOKEN_PLACEHOLDER, Entries, Host,
            Integrations, PHONE_TOKEN_PLACEHOLDER, StdioMount, SystemPrompt, ThreadRecord,
            TurnContext, TurnRequest, asks_for_everything, resolve_claude_instance,
            selected_instance,
        },
        prompt::{Departments, HostPlatform, PromptBot, PromptConfig, PromptWorkspace, TurnInput},
    },
    registry::{Part, pin_bot_turn_folder, read_leased_part},
    workspace_lease::WorkspaceLease,
};
use serde_json::Value;
use std::{
    env,
    ffi::{OsStr, OsString},
    io,
    path::Path,
    sync::OnceLock,
};

pub(super) struct PreparedTurn {
    pub request: TurnRequest,
    pub instance: ClaudeInstance,
    pub host: Host,
    config_bytes: Vec<u8>,
    roster: Value,
    bot_id: String,
    thread_id: String,
    pub pinned_cwd: Option<String>,
}

impl PreparedTurn {
    pub(super) fn revalidate(&self, lease: &WorkspaceLease) -> io::Result<()> {
        revalidate(
            lease,
            &self.config_bytes,
            &self.roster,
            (&self.bot_id, &self.thread_id),
        )
    }
}

/// What a launch depends on: the configuration and roster as preparation read them.
#[derive(Clone)]
pub(super) struct Check {
    config_bytes: Vec<u8>,
    roster: Value,
    bot_id: String,
    thread_id: String,
}

impl Check {
    pub(super) fn settings(&self) -> &[u8] {
        &self.config_bytes
    }

    pub(super) fn roster(&self) -> &Value {
        &self.roster
    }

    pub(super) fn config(&self) -> Value {
        serde_json::from_slice(&self.config_bytes).unwrap_or(Value::Null)
    }

    pub(super) fn run(&self, lease: &WorkspaceLease) -> io::Result<()> {
        revalidate(
            lease,
            &self.config_bytes,
            &self.roster,
            (&self.bot_id, &self.thread_id),
        )
    }
}

/// A turn on an engine that isn't Claude, whole: what the driver is handed, and what its launch depends on.
pub(super) struct PreparedEngine {
    /// The turn with the mounts' token placeholders still in it.
    pub turn: Value,
    pub launch: super::engine_link::Launch,
    pub instance_id: String,
    pub rewound: bool,
    pub check: Check,
    pub pinned_cwd: Option<String>,
}

pub(super) enum Prepared {
    Claude(Box<PreparedTurn>),
    Engine(Box<PreparedEngine>),
}

impl Prepared {
    pub(super) fn pinned_cwd(&self) -> Option<&String> {
        match self {
            Self::Claude(turn) => turn.pinned_cwd.as_ref(),
            Self::Engine(turn) => turn.pinned_cwd.as_ref(),
        }
    }

    fn pin(&mut self, cwd: Option<String>) {
        match self {
            Self::Claude(turn) => turn.pinned_cwd = cwd,
            Self::Engine(turn) => turn.pinned_cwd = cwd,
        }
    }
}

fn revalidate(
    lease: &WorkspaceLease,
    config_bytes: &[u8],
    roster: &Value,
    (bot_id, thread_id): (&str, &str),
) -> io::Result<()> {
    lease.ensure_current()?;
    let root = lease.open_root()?;
    if config_bytes != provider_settings::read_config(&root)?
        || *roster != launch_roster(read_roster(lease)?, bot_id, thread_id)
    {
        return Err(invalid(
            "Claude turn configuration changed during preparation",
        ));
    }
    Ok(())
}

pub(super) fn prepare(
    conversations: &ConversationWrites,
    lease: &WorkspaceLease,
    target: &TurnTarget,
    text: &TurnText,
    request_id: &str,
    hook_url: &str,
) -> io::Result<Prepared> {
    if !folder_id(&target.bot_id) || !folder_id(&target.thread) {
        return Err(invalid("invalid Claude conversation ID"));
    }
    lease.ensure_current()?;
    let root = lease.open_root()?;
    let workspaces = folder::ensure_private_dir(&root, "workspaces")?;
    folder::ensure_private_dir(&workspaces, &target.bot_id)?;
    let task_workspaces = folder::ensure_private_dir(&root, "task-workspaces")?;
    let bot_task_workspaces = folder::ensure_private_dir(&task_workspaces, &target.bot_id)?;
    folder::ensure_private_dir(&bot_task_workspaces, &target.thread)?;
    let private_folder = lease
        .configured_directory()
        .join("task-workspaces")
        .join(&target.bot_id)
        .join(&target.thread);
    let private_folder = private_folder
        .to_str()
        .ok_or_else(|| invalid("workspace path is not UTF-8"))?;
    let host = host(lease)?;

    let first = build(
        conversations,
        lease,
        target,
        text,
        request_id,
        &host,
        &Places {
            private_folder,
            hook_url,
        },
    )?;
    let Some(pinned) = first.pinned else {
        return Ok(first.turn);
    };
    let (cwd, reset) =
        pin_bot_turn_folder(lease, &target.bot_id, &target.thread, private_folder, false)?;
    if (cwd.as_deref(), reset) != (pinned.0.as_deref(), pinned.1) {
        return Err(invalid("Claude turn folder changed during preparation"));
    }
    let second = build(
        conversations,
        lease,
        target,
        text,
        request_id,
        &host,
        &Places {
            private_folder,
            hook_url,
        },
    )?;
    if second.pinned.is_some() || second.cwd != first.cwd {
        return Err(invalid("Claude turn folder changed during preparation"));
    }
    let mut turn = second.turn;
    turn.pin(cwd);
    Ok(turn)
}

struct Places<'a> {
    private_folder: &'a str,
    hook_url: &'a str,
}

struct Built {
    turn: Prepared,
    cwd: Option<String>,
    pinned: Option<(Option<String>, bool)>,
}

fn build(
    conversations: &ConversationWrites,
    lease: &WorkspaceLease,
    target: &TurnTarget,
    text: &TurnText,
    request_id: &str,
    host: &Host,
    places: &Places,
) -> io::Result<Built> {
    lease.ensure_current()?;
    let root = lease.open_root()?;
    let config_bytes = provider_settings::read_config(&root)?;
    let config_input = if config_bytes.is_empty() {
        b"{}".as_slice()
    } else {
        &config_bytes
    };
    let config: Value = serde_json::from_slice(config_input)?;
    let roster = read_roster(lease)?;
    let bots = roster
        .as_array()
        .ok_or_else(|| invalid("invalid bot roster"))?;
    let bot_row = bots
        .iter()
        .find(|bot| bot["id"] == target.bot_id)
        .ok_or_else(|| invalid("Claude bot is unavailable"))?;
    let task_row = bot_row["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|task| task["threadId"] == target.thread && task["botApi"] != true)
        .ok_or_else(|| invalid("Claude conversation is unavailable"))?;
    let mut bot: BotRecord = serde_json::from_value(bot_row.clone())?;
    let thread: ThreadRecord = serde_json::from_value(task_row.clone())?;
    if bot.model_selection.as_ref().is_none_or(Value::is_null) {
        bot.model_selection = config.get("defaultModelSelection").cloned();
    }
    let folder = thread.turn_folder(&bot, places.private_folder, false)?;
    let pinned = folder
        .pin
        .then(|| (folder.cwd.map(str::to_owned), folder.reset_cursors));
    let selected = folder.cwd.map(str::to_owned);
    let cwd = folder.cwd.map(Path::new);

    let selected_engine = selected_instance(config_input, &bot, &thread, "claude")?;
    let acp = selected_engine
        .as_ref()
        .and_then(|(_, driver)| acp::Engine::from_kind(driver));
    let api = selected_engine
        .as_ref()
        .and_then(|(_, driver)| chat_api::Engine::from_kind(driver));
    let engine = selected_engine
        .filter(|(_, driver)| driver == "codex" || acp.is_some() || api.is_some())
        .map(|(id, _)| id);
    if engine.is_some() && !asks_for_everything(&bot, &thread, host.default_approval) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Claude dispatch requires Ask approval",
        ));
    }
    let instance = match &engine {
        Some(_) => None,
        None => Some(resolve_claude_instance(
            config_input,
            &bot,
            &thread,
            "claude",
            OsStr::new(&host.augmented_path),
        )?),
    };
    let departments = match folder::read(&root, "section-contexts.json", 1024 * 1024) {
        Ok(bytes) => Departments::from_record(&serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Departments::default(),
        Err(error) => return Err(error),
    };
    let workspace = PromptWorkspace {
        data_dir: lease.configured_directory().to_owned(),
        bots: bots.iter().map(PromptBot::from_record).collect(),
        config: PromptConfig::from_record(&config),
        departments,
        team_memory: lease.directory().join("team-memory.json").try_exists()?,
    };
    let mut history = conversations.history.claude_prompt_history(
        &target.thread,
        request_id,
        bot_row["name"].as_str().unwrap_or_default(),
        thread.rewound,
        config["context"]["rebuildBytes"]
            .as_u64()
            .and_then(|bytes| usize::try_from(bytes).ok())
            .unwrap_or(24_000),
    )?;
    let prompt = text.prompt();
    let takes_pictures = api.is_none() && acp.as_ref().is_none_or(|engine| engine.takes_pictures());
    let (prompt, pictures) = if engine.is_some() && takes_pictures {
        let found = super::codex_images::extract(
            &prompt,
            &lease.configured_directory().join("attachments"),
        )
        .map_err(|words| io::Error::new(io::ErrorKind::InvalidInput, words))?;
        (found.text, found.images)
    } else {
        (prompt.into_owned(), Vec::new())
    };
    let transcript = history.transcript.clone();
    let has_current_picture = !pictures.is_empty();
    let pictures = match engine.as_deref().filter(|_| takes_pictures) {
        Some(instance) => {
            let (fresh, external) =
                thread.replay_reasons(instance, history.has_prior_user_message());
            if thread.rewound || fresh || external {
                let store = lease.configured_directory().join("attachments");
                let mut earlier =
                    super::codex_images::replay(&mut history.transcript, &pictures, &store);
                earlier.extend(pictures);
                earlier
            } else {
                pictures
            }
        }
        None => pictures,
    };
    let data = data_mount(host, places.hook_url, bot_row);
    let data_guide = data_guide(
        data.is_some(),
        lease,
        &target.bot_id,
        &target.thread,
        &prompt,
    );
    let input = TurnInput {
        bot_id: &target.bot_id,
        thread_id: &target.thread,
        cwd,
        platform: if cfg!(target_os = "macos") {
            HostPlatform::MacOs
        } else {
            HostPlatform::Linux
        },
        clock: Some(crate::time_zone::turn_clock()),
        text: &prompt,
        history,
        busy_teammates: Vec::new(),
        data_guide,
        engine_images: engine
            .as_deref()
            .filter(|_| acp.is_none() && api.is_none())
            .is_some_and(|instance| engine_makes_pictures(&config, instance, bot_row)),
    };
    if let Some(instance_id) = engine {
        let turn = super::codex_turn::prepare(super::codex_turn::Inputs {
            lease,
            host,
            config: &config,
            workspace: &workspace,
            input: &input,
            bot: &bot,
            thread: &thread,
            instance_id,
            acp,
            api,
            transcript,
            private_folder: places.private_folder,
            pictures,
            has_current_picture,
            mounts: [
                Some((
                    "agents",
                    super::agents_mount::agents_mount(
                        &host.backend_executable,
                        places.hook_url,
                        &config,
                        bot_row,
                        task_row,
                        &target.thread,
                    ),
                )),
                data.map(|mount| ("data", mount)),
                phone_mount(host, places.hook_url, &config)?.map(|mount| ("phone", mount)),
            ]
            .into_iter()
            .flatten()
            .collect(),
        })?;
        lease.ensure_current()?;
        return Ok(Built {
            turn: Prepared::Engine(Box::new(PreparedEngine {
                turn: turn.turn,
                launch: turn.launch,
                instance_id: turn.instance_id,
                rewound: turn.rewound,
                check: Check {
                    config_bytes,
                    roster: launch_roster(roster, &target.bot_id, &target.thread),
                    bot_id: target.bot_id.clone(),
                    thread_id: target.thread.clone(),
                },
                pinned_cwd: None,
            })),
            cwd: selected,
            pinned,
        });
    }
    let instance = instance.expect("a Claude turn resolved its instance");
    let context = TurnContext {
        cwd: host.home.clone(),
        system: SystemPrompt::Absent,
        text: String::new(),
        allow_resume: true,
        has_prior_user_message: false,
        integrations: Integrations {
            phone: phone_mount(host, places.hook_url, &config)?,
            agents: Some(super::agents_mount::agents_mount(
                &host.backend_executable,
                places.hook_url,
                &config,
                bot_row,
                task_row,
                &target.thread,
            )),
            hook_url: (env::var("OMB_HOOKS").as_deref() != Ok("0"))
                .then(|| places.hook_url.to_owned()),
            data,
            ..Integrations::default()
        },
        user_skills_dir: super::user_skills::user_skills_dir(
            &root,
            lease.configured_directory(),
            &config,
            Path::new(&host.home),
            cwd,
        ),
        tool_search_setting: None,
        settings_deny: Vec::new(),
        disabled_native_skills: super::native_skills::disabled_native_skills(&root, &target.bot_id),
    }
    .with_workspace_prompt(&workspace, &input, &thread, &instance)
    .map_err(io::Error::other)?;
    let request = TurnRequest::from_records(
        &instance,
        host,
        &bot,
        &thread,
        context,
        &uuid::Uuid::new_v4().to_string(),
    )
    .map_err(io::Error::other)?;
    if request.approval() != ApprovalMode::Ask {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Claude dispatch requires Ask approval",
        ));
    }
    lease.ensure_current()?;
    Ok(Built {
        turn: Prepared::Claude(Box::new(PreparedTurn {
            request,
            instance,
            host: host.clone(),
            config_bytes,
            roster: launch_roster(roster, &target.bot_id, &target.thread),
            bot_id: target.bot_id.clone(),
            thread_id: target.thread.clone(),
            pinned_cwd: None,
        })),
        cwd: selected,
        pinned,
    })
}

/// Pinned Node's `dataIntegration`: the Data server on every turn unless the bot turned Data off. Only a backend built
/// with the `data` feature has the engine behind it.
fn data_mount(host: &Host, harness_url: &str, bot: &Value) -> Option<StdioMount> {
    if !cfg!(feature = "data") {
        return None;
    }
    let off = bot["toolsOff"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|group| group == "data");
    (!off).then(|| StdioMount {
        command: host.backend_executable.clone(),
        args: vec!["mcp".into(), "data".into()],
        env: [
            ("OMB_HARNESS_URL", harness_url.to_owned()),
            ("OMB_MCP_TOKEN_DATA", DATA_TOKEN_PLACEHOLDER.to_owned()),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect(),
    })
}

/// Pinned Node's `dataPrompts`: the guide where the bot has used Data or the person asks for Data work, else the pointer.
fn data_guide(
    mounted: bool,
    lease: &WorkspaceLease,
    bot_id: &str,
    thread_id: &str,
    text: &str,
) -> bool {
    mounted
        && omb_backend::data::data_guide(thread_id, || {
            omb_backend::data::bot_has_data(&lease.directory().join("bots").join(bot_id))
                || omb_backend::data::mentions_data_work(text)
        })
}

fn phone_mount(host: &Host, harness_url: &str, config: &Value) -> io::Result<Option<StdioMount>> {
    if [
        "OMB_CLOUD_ROLE",
        "OMB_CLOUD_MACHINE_ID",
        "OMB_CLOUD_ADMIN_URL",
        "OMB_CLOUD_BOOTSTRAP_SECRET",
        "OMB_ADMIN_URL",
        "OMB_ADMIN_WORKSPACE",
        "OMB_ADMIN_MEMBERSHIP",
    ]
    .iter()
    .any(|key| host.env.contains(key))
    {
        return Ok(None);
    }
    if config["features"]["usbPhoneTakeover"] == true {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "USB phone takeover is not available on the Rust backend",
        ));
    }
    let mut env: Entries<String> = [
        ("OMB_HARNESS_URL", harness_url.to_owned()),
        ("OMB_PHONE_TOKEN", PHONE_TOKEN_PLACEHOLDER.to_owned()),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value))
    .collect();
    for key in ["OMB_ADB_PATH", "OMB_RESOURCES_PATH", "PH_ANDROID_SERIAL"] {
        if let Some(value) = host.env.get(key).filter(|value| !value.is_empty()) {
            env.set(key, value.clone());
        }
    }
    Ok(Some(StdioMount {
        command: host.backend_executable.clone(),
        args: vec!["mcp".into(), "phone".into()],
        env,
    }))
}

fn folder_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// What the server notes as messages arrive and are read. No launch depends on it.
const NOTED: [&str; 5] = [
    "unread",
    "lastReadMessageId",
    "updatedAt",
    "lastThreadOrderAt",
    "askedAt",
];

/// The roster a launch depends on: every bot, but of the threads only the one that runs. A turn saves its time, usage and
/// cursor on its own thread, so another thread's must not cancel this launch.
fn launch_roster(mut roster: Value, bot_id: &str, thread_id: &str) -> Value {
    for bot in roster.as_array_mut().into_iter().flatten() {
        let requested_bot = bot["id"] == bot_id;
        let selected = requested_bot && bot["threadId"] == thread_id;
        if let Some(fields) = bot.as_object_mut() {
            fields.remove("mainThreadKept");
            fields.retain(|name, _| !NOTED.contains(&name.as_str()));
            if !selected {
                fields.remove("resumeCursors");
                fields.remove("rewound");
            }
        }
        if let Some(tasks) = bot.get_mut("tasks").and_then(Value::as_array_mut) {
            tasks.retain(|task| requested_bot && task["threadId"] == thread_id);
            for task in tasks {
                if let Some(fields) = task.as_object_mut() {
                    fields.retain(|name, _| !NOTED.contains(&name.as_str()));
                }
            }
        }
    }
    roster
}

fn read_roster(lease: &WorkspaceLease) -> io::Result<Value> {
    read_leased_part(lease, Part::Bots)
        .map_err(|_| io::Error::other("could not load Claude bot roster"))
}

fn host(lease: &WorkspaceLease) -> io::Result<Host> {
    let path = env::var("PATH").map_err(io::Error::other)?;
    let home = env::var("HOME").map_err(io::Error::other)?;
    if !Path::new(&home).is_absolute() {
        return Err(invalid("Claude host HOME must be absolute"));
    }
    Ok(Host {
        data_dir: lease
            .directory()
            .to_str()
            .ok_or_else(|| invalid("workspace path is not UTF-8"))?
            .to_owned(),
        home,
        env: host_environment(env::vars_os()),
        augmented_path: path,
        backend_executable: env::current_exe()?
            .into_os_string()
            .into_string()
            .map_err(|_| invalid("backend path is not UTF-8"))?,
        engine_tag: Some(engine_run_tag().to_owned()),
        default_approval: ApprovalMode::Ask,
    })
}

fn host_environment(vars: impl Iterator<Item = (OsString, OsString)>) -> Entries<String> {
    vars.filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(key, _)| key != "OMB_CLAUDE_DISPATCH")
        .collect()
}

/// `engineRunTag`: 32 hex digits drawn once per server run and set as `OMB_ENGINE_TAG` on every engine process.
fn engine_run_tag() -> &'static str {
    static TAG: OnceLock<String> = OnceLock::new();
    TAG.get_or_init(|| {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).expect("the system random source");
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    })
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Whether a new conversation of this bot runs on an engine that gets a hand-off's pictures as Node gives them: as pictures, or
/// as files named in the words where the engine takes no pictures. A Claude turn here gets neither yet.
pub(in crate::workspace) fn pictures_reach(
    lease: &WorkspaceLease,
    bot: &Value,
) -> io::Result<bool> {
    let config = provider_settings::read_config(&lease.open_root()?)?;
    let config: &[u8] = if config.is_empty() { b"{}" } else { &config };
    let mut bot: BotRecord = serde_json::from_value(bot.clone())?;
    if bot.model_selection.as_ref().is_none_or(Value::is_null) {
        let config: Value = serde_json::from_slice(config)?;
        bot.model_selection = config.get("defaultModelSelection").cloned();
    }
    let selected = selected_instance(config, &bot, &ThreadRecord::default(), "claude")?;
    Ok(selected
        .is_some_and(|(_, driver)| driver == "codex" || acp::Engine::from_kind(&driver).is_some()))
}

/// Node's `botEngineImageTool` for Codex, taking the sign-in as the plain Codex login a turn needs to run at all.
fn engine_makes_pictures(config: &Value, instance: &str, bot: &Value) -> bool {
    let entry = &config["instances"][instance];
    let custom_provider = bot["modelSelection"]["model"]
        .as_str()
        .is_some_and(|model| model.contains("::"));
    !matches!(entry["access"].as_str(), Some("api" | "custom")) && !custom_provider
}

#[cfg(test)]
mod tests {
    use super::{engine_run_tag, host_environment, launch_roster};
    use serde_json::json;
    use std::ffi::OsString;

    #[test]
    fn the_claude_host_environment_leaves_out_the_dispatch_switch_and_tags_the_run() {
        let vars = [("OMB_CLAUDE_DISPATCH", "1"), ("HOME", "/h")]
            .map(|(key, value)| (OsString::from(key), OsString::from(value)));
        let env = host_environment(vars.into_iter());
        assert_eq!(env.keys().collect::<Vec<_>>(), ["HOME"]);
        let tag = engine_run_tag();
        assert_eq!(tag.len(), 32);
        assert!(tag.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(tag, engine_run_tag());
    }

    #[test]
    fn desktop_phone_mount_keeps_the_turn_token_and_refuses_unsupported_takeover() {
        use omb_backend::engine::claude_invocation::{
            ApprovalMode, Entries, Host, PHONE_TOKEN_PLACEHOLDER,
        };
        let mut host = Host {
            data_dir: "/fixture".into(),
            home: "/fixture".into(),
            env: Entries::default(),
            augmented_path: "/fixture/bin".into(),
            backend_executable: "/fixture/backend".into(),
            engine_tag: None,
            default_approval: ApprovalMode::Ask,
        };
        let mounted = super::phone_mount(&host, "http://127.0.0.1:1234", &json!({}))
            .unwrap()
            .unwrap();
        assert_eq!(mounted.args, ["mcp", "phone"]);
        assert_eq!(mounted.command, "/fixture/backend");
        assert_eq!(
            mounted.env.get("OMB_PHONE_TOKEN").unwrap(),
            PHONE_TOKEN_PLACEHOLDER
        );
        assert!(
            super::phone_mount(
                &host,
                "http://127.0.0.1:1234",
                &json!({"features":{"usbPhoneTakeover":true}})
            )
            .is_err()
        );
        host.env.set("OMB_ADMIN_WORKSPACE", "fixture".into());
        assert!(
            super::phone_mount(&host, "http://127.0.0.1:1234", &json!({}))
                .unwrap()
                .is_none()
        );
    }

    /// The servers a desktop Claude turn mounts, against pinned Node's invocation summary (`agents`, `data`, `phone`).
    #[cfg(feature = "data")]
    #[test]
    fn a_desktop_turn_mounts_data_beside_phone_like_pinned_node() {
        use omb_backend::engine::claude_invocation::{
            ApprovalMode, DATA_TOKEN_PLACEHOLDER, Entries, Host,
        };
        let host = Host {
            data_dir: "/fixture".into(),
            home: "/fixture".into(),
            env: Entries::default(),
            augmented_path: "/fixture/bin".into(),
            backend_executable: "/fixture/backend".into(),
            engine_tag: None,
            default_approval: ApprovalMode::Ask,
        };
        let summary: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../verification/baselines/2026-12-14-pinned/claude-invocation.json"
        ))
        .unwrap();
        let data = super::data_mount(
            &host,
            "http://127.0.0.1:1234",
            &json!({"toolsOff": ["pages"]}),
        )
        .unwrap();
        assert_eq!(
            (data.command.as_str(), data.args.clone()),
            (
                "/fixture/backend",
                vec!["mcp".to_owned(), "data".to_owned()]
            )
        );
        assert_eq!(
            data.env.get("OMB_MCP_TOKEN_DATA").unwrap(),
            DATA_TOKEN_PLACEHOLDER
        );
        assert_eq!(
            data.env.get("OMB_HARNESS_URL").unwrap(),
            "http://127.0.0.1:1234"
        );
        let phone = super::phone_mount(&host, "http://127.0.0.1:1234", &json!({})).unwrap();
        let mut mounted = vec!["agents"];
        mounted.extend(phone.map(|_| "phone"));
        mounted.push("data");
        mounted.sort_unstable();
        assert_eq!(json!(mounted), summary["node"]["mcpServers"]);
        assert!(
            super::data_mount(
                &host,
                "http://127.0.0.1:1234",
                &json!({"toolsOff": ["data"]})
            )
            .is_none()
        );
    }

    #[test]
    fn another_threads_first_question_keeps_the_launch_roster() {
        let roster = json!([{"id": "bot", "tasks": [
            {"threadId": "a", "title": "New thread"}, {"threadId": "b", "title": "New thread"}]}]);
        let mut asked = roster.clone();
        asked[0]["tasks"][1]["title"] = json!("Hello");
        asked[0]["tasks"][1]["askedAt"] = json!(5);
        asked[0]["tasks"][1]["titleMode"] = json!("automatic");
        asked[0]["tasks"][1]["updatedAt"] = json!(5);
        asked[0]["tasks"][1]["usage"] = json!({"turns": 1});
        asked[0]["mainThreadKept"] = json!({"id": "b"});
        assert_eq!(
            launch_roster(roster, "bot", "a"),
            launch_roster(asked.clone(), "bot", "a")
        );
        asked[0]["tasks"][0]["title"] = json!("Hello");
        assert_ne!(
            launch_roster(asked.clone(), "bot", "a"),
            launch_roster(
                json!([{"id": "bot", "tasks": [
            {"threadId": "a", "title": "New thread"}, {"threadId": "b", "title": "Hello"}]}]),
                "bot",
                "a"
            )
        );
    }

    #[test]
    fn what_other_messages_note_keeps_the_launch_roster_and_a_changed_right_does_not() {
        let roster = json!([
            {"id": "bot", "threadId": "main", "unread": false, "approvalMode": "ask",
             "modelSelection": {"model": "a"}, "tasks": [
                {"threadId": "chat", "unread": false, "updatedAt": 1, "lastThreadOrderAt": 1, "cwd": "/a"}]},
            {"id": "other", "unread": false, "approvalMode": "ask", "tasks": []}
        ]);
        let before = launch_roster(roster.clone(), "bot", "chat");
        let mut noted = roster.clone();
        noted[0]["unread"] = json!(true);
        noted[1]["unread"] = json!(true);
        for key in ["updatedAt", "lastThreadOrderAt", "askedAt"] {
            noted[0]["tasks"][0][key] = json!(9);
        }
        noted[0]["tasks"][0]["unread"] = json!(true);
        assert_eq!(before, launch_roster(noted, "bot", "chat"));
        for (path, value) in [
            ("/0/approvalMode", json!("full")),
            ("/0/modelSelection/model", json!("b")),
            ("/0/tasks/0/cwd", json!("/b")),
            ("/1/approvalMode", json!("full")),
        ] {
            let mut changed = roster.clone();
            *changed.pointer_mut(path).unwrap() = value;
            assert_ne!(before, launch_roster(changed, "bot", "chat"), "{path}");
        }
    }

    #[test]
    fn phone_read_ack_preserves_launch_roster() {
        let roster = json!([{"id": "bot", "tasks": [{"threadId": "chat"}]}]);
        let mut updated = roster.clone();
        updated[0]["tasks"][0]["lastReadMessageId"] = json!("message");
        assert_eq!(
            launch_roster(roster.clone(), "bot", "chat"),
            launch_roster(updated.clone(), "bot", "chat")
        );

        updated[0]["tasks"][0]["cwd"] = json!("/different-workspace");
        assert_ne!(
            launch_roster(roster, "bot", "chat"),
            launch_roster(updated, "bot", "chat")
        );
    }

    #[test]
    fn only_the_requested_threads_cursor_can_invalidate_preparation() {
        let roster = json!([{
            "id": "bot", "threadId": "selected", "tasks": [
                {"threadId": "selected", "rewound": true}, {"threadId": "background"}
            ]
        }]);
        let mut updated = roster.clone();
        updated[0]["resumeCursors"] = json!({"claude": "session"});
        updated[0]["rewound"] = json!(false);
        updated[0]["tasks"][0] = json!({
            "threadId": "selected", "rewound": false,
            "resumeCursors": {"claude": "session"}, "lastInstanceId": "claude"
        });
        let selected_before = launch_roster(roster.clone(), "bot", "selected");
        let background_before = launch_roster(roster, "bot", "background");
        assert_ne!(
            selected_before,
            launch_roster(updated.clone(), "bot", "selected")
        );
        assert_eq!(
            background_before,
            launch_roster(updated.clone(), "bot", "background")
        );

        updated[0]["tasks"][1]["approvalMode"] = json!("full");
        assert_ne!(
            background_before,
            launch_roster(updated, "bot", "background")
        );
    }
}
