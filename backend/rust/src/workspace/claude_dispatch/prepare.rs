use crate::workspace::{
    folder, provider_settings, turn_target::TurnTarget, turn_text::TurnText,
    writable::ConversationWrites,
};
use omb_backend::{
    engine::{
        claude_invocation::{
            ApprovalMode, BotRecord, ClaudeInstance, Host, Integrations, SystemPrompt,
            ThreadRecord, TurnContext, TurnRequest, resolve_claude_instance,
        },
        prompt::{Departments, HostPlatform, PromptBot, PromptConfig, PromptWorkspace, TurnInput},
    },
    registry::{Part, read_leased_part},
    workspace_lease::WorkspaceLease,
};
use serde_json::Value;
use std::{
    env,
    ffi::OsStr,
    io,
    path::{Component, Path},
};

pub(super) struct PreparedTurn {
    pub request: TurnRequest,
    pub instance: ClaudeInstance,
    pub host: Host,
    config_bytes: Vec<u8>,
    roster: Value,
    bot_id: String,
    thread_id: String,
}

impl PreparedTurn {
    pub(super) fn revalidate(&self, lease: &WorkspaceLease) -> io::Result<()> {
        lease.ensure_current()?;
        let root = lease.open_root()?;
        if self.config_bytes != provider_settings::read_config(&root)?
            || self.roster != launch_roster(read_roster(lease)?, &self.bot_id, &self.thread_id)
        {
            return Err(invalid(
                "Claude turn configuration changed during preparation",
            ));
        }
        Ok(())
    }
}

pub(super) fn prepare(
    conversations: &ConversationWrites,
    lease: &WorkspaceLease,
    target: &TurnTarget,
    text: &TurnText,
    request_id: &str,
) -> io::Result<PreparedTurn> {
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
    if bot_row["cwd"].as_str().is_some_and(|cwd| !cwd.is_empty())
        || task_row["cwd"].as_str().is_some_and(|cwd| !cwd.is_empty())
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "configured turn folder is unavailable",
        ));
    }

    let host = host(lease)?;
    let instance = resolve_claude_instance(
        config_input,
        &bot,
        &thread,
        "claude",
        OsStr::new(&host.augmented_path),
    )?;
    if instance.tools.as_deref() != Some(&[]) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Claude dispatch requires an explicit empty tools list",
        ));
    }
    let departments = match folder::read(&root, "section-contexts.json", 1024 * 1024) {
        Ok(bytes) => Departments::from_record(&serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Departments::default(),
        Err(error) => return Err(error),
    };
    let workspace = PromptWorkspace {
        data_dir: lease.directory().to_owned(),
        bots: bots.iter().map(PromptBot::from_record).collect(),
        config: PromptConfig::from_record(&config),
        departments,
        team_memory: lease.directory().join("team-memory.json").try_exists()?,
    };
    let mut bot_id_components = Path::new(&target.bot_id).components();
    if !matches!(bot_id_components.next(), Some(Component::Normal(id)) if id == OsStr::new(&target.bot_id))
        || bot_id_components.next().is_some()
    {
        return Err(invalid("invalid Claude bot ID"));
    }
    let workspaces = folder::ensure_private_dir(&root, "workspaces")?;
    folder::ensure_private_dir(&workspaces, &target.bot_id)?;
    let cwd = workspace.workspace_dir(&target.bot_id);
    let history = conversations.history.claude_prompt_history(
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
    let input = TurnInput {
        bot_id: &target.bot_id,
        thread_id: &target.thread,
        cwd: &cwd,
        platform: if cfg!(target_os = "macos") {
            HostPlatform::MacOs
        } else {
            HostPlatform::Linux
        },
        clock: None,
        text: &prompt,
        history,
        busy_teammates: Vec::new(),
    };
    let context = TurnContext {
        cwd: String::new(),
        system: SystemPrompt::Absent,
        text: String::new(),
        allow_resume: true,
        has_prior_user_message: false,
        integrations: Integrations::default(),
        user_skills_dir: None,
        tool_search_setting: None,
        settings_deny: Vec::new(),
        disabled_native_skills: Vec::new(),
    }
    .with_workspace_prompt(&workspace, &input, &thread, &instance)
    .map_err(io::Error::other)?;
    let request = TurnRequest::from_records(
        &instance,
        &host,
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
    Ok(PreparedTurn {
        request,
        instance,
        host,
        config_bytes,
        roster: launch_roster(roster, &target.bot_id, &target.thread),
        bot_id: target.bot_id.clone(),
        thread_id: target.thread.clone(),
    })
}

fn launch_roster(mut roster: Value, bot_id: &str, thread_id: &str) -> Value {
    for bot in roster.as_array_mut().into_iter().flatten() {
        let requested_bot = bot["id"] == bot_id;
        if !(requested_bot && bot["threadId"] == thread_id)
            && let Some(fields) = bot.as_object_mut()
        {
            fields.remove("resumeCursors");
            fields.remove("rewound");
        }
        for task in bot
            .get_mut("tasks")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let requested_task = requested_bot && task["threadId"] == thread_id;
            if let Some(fields) = task.as_object_mut() {
                fields.remove("lastReadMessageId");
                if !requested_task {
                    fields.remove("resumeCursors");
                    fields.remove("rewound");
                    fields.remove("lastInstanceId");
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
        env: env::vars_os()
            .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
            .collect(),
        augmented_path: path,
        backend_executable: env::current_exe()?
            .into_os_string()
            .into_string()
            .map_err(|_| invalid("backend path is not UTF-8"))?,
        engine_tag: None,
        default_approval: ApprovalMode::Ask,
    })
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::launch_roster;
    use serde_json::json;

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
