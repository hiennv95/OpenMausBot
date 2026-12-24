use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer};
use serde_json::Value;

use super::js;

/// A field as JavaScript sees it: `None` is `undefined`, `Some(Value::Null)` is `null`.
type Field = Option<Value>;

fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Field, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

fn nullish(field: &Field) -> bool {
    matches!(field, None | Some(Value::Null))
}

/// The persisted `BotRecord` fields a turn's invocation depends on (`server/store.ts`, `bots.json`).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotRecord {
    pub id: String,
    pub cwd: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub approval_mode: Field,
    #[serde(default, deserialize_with = "present")]
    pub auto_approve: Field,
    #[serde(default, deserialize_with = "present")]
    pub approval_grant: Field,
    #[serde(default, deserialize_with = "present")]
    pub model_selection: Field,
}

/// The persisted `TaskRecord` fields of the conversation the turn runs in.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadRecord {
    pub thread_id: String,
    #[serde(default, deserialize_with = "present")]
    pub cwd: Field,
    #[serde(default)]
    pub rewound: bool,
    #[serde(default, deserialize_with = "present")]
    pub approval_mode: Field,
    #[serde(default, deserialize_with = "present")]
    pub auto_approve: Field,
    #[serde(default, deserialize_with = "present")]
    pub model_selection: Field,
    #[serde(default)]
    pub resume_cursors: BTreeMap<String, Value>,
    pub last_instance_id: Option<String>,
}

/// Folder selection for a Claude CLI turn. A null folder pin preserves the
/// launch behavior of a legacy task that already has a provider cursor.
#[derive(Debug, PartialEq, Eq)]
pub struct TurnFolder<'a> {
    pub cwd: Option<&'a str>,
    pub pin: bool,
    pub reset_cursors: bool,
}

impl<'a> TurnFolder<'a> {
    pub fn launch_cwd(&self, home: &'a str) -> &'a str {
        self.cwd.unwrap_or(home)
    }
}

impl ThreadRecord {
    pub fn turn_folder<'a>(
        &'a self,
        bot: &'a BotRecord,
        private_folder: &'a str,
        keeps_private_folder: bool,
    ) -> std::io::Result<TurnFolder<'a>> {
        let cwd = match &self.cwd {
            None | Some(Value::Null) => None,
            Some(Value::String(cwd)) => Some(cwd.as_str()),
            Some(_) => return Err(std::io::ErrorKind::InvalidData.into()),
        };
        let bot_cwd = bot.cwd.as_deref().filter(|cwd| !cwd.is_empty());
        if !keeps_private_folder && let (Some(current), Some(next)) = (cwd, bot_cwd) {
            let mut parts = current.rsplit(['/', '\\']).filter(|part| !part.is_empty());
            let own = parts.next() == Some(self.thread_id.as_str())
                && parts.next() == Some(bot.id.as_str())
                && parts.next() == Some("task-workspaces");
            if own
                || (!current.is_empty()
                    && !std::path::Path::new(current).exists()
                    && std::path::Path::new(next).exists())
            {
                return Ok(TurnFolder {
                    cwd: Some(next),
                    pin: true,
                    reset_cursors: true,
                });
            }
        }
        let pin = self.cwd.is_none();
        let cwd = if !pin {
            cwd
        } else if keeps_private_folder {
            Some(private_folder)
        } else if self.resume_cursors.is_empty() {
            bot_cwd.or(Some(private_folder))
        } else {
            None
        };
        Ok(TurnFolder {
            cwd,
            pin,
            reset_cursors: false,
        })
    }

    pub fn replay_reasons(&self, instance: &str, has_prior_user: bool) -> (bool, bool) {
        let previous = self.last_instance_id.as_deref();
        let external = previous.is_some_and(|id| id.starts_with("__openmaus_external_context__:"));
        let matching_provider = match previous {
            Some(id) => id == instance,
            None => self.resume_cursors.len() == 1,
        };
        let fresh = has_prior_user
            && !external
            && (!matching_provider || !self.resume_cursors.contains_key(instance));
        (fresh, external)
    }
}

/// `ApprovalMode` from `packages/phone-protocol/src/approval-mode.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalMode {
    Ask,
    Edits,
    Auto,
    Full,
    Custom,
}

impl ApprovalMode {
    fn parse(value: &Value) -> Option<Self> {
        match value.as_str()? {
            "ask" => Some(Self::Ask),
            "edits" => Some(Self::Edits),
            "auto" => Some(Self::Auto),
            "full" => Some(Self::Full),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSelection {
    pub instance_id: String,
    pub model: String,
    pub effort: Option<String>,
}

/// `approvalModeForTurn` for a conversation the person drives, over the bot as `projectBotForTask` shows it for that
/// thread.
pub(super) fn turn_approval(
    bot: &BotRecord,
    thread: &ThreadRecord,
    default: ApprovalMode,
) -> ApprovalMode {
    let mode = unmapped_approval(bot, thread, default).0;
    if mode == ApprovalMode::Custom {
        ApprovalMode::Ask
    } else {
        mode
    }
}

/// Whether the turn's level is Ask by the person's own setting: `turn_approval` also answers Ask for a custom level and for
/// a standing grant, which a caller that must not run without a person's answer cannot take for Ask.
pub fn asks_for_everything(bot: &BotRecord, thread: &ThreadRecord, default: ApprovalMode) -> bool {
    let (mode, granted) = unmapped_approval(bot, thread, default);
    mode == ApprovalMode::Ask && !granted
}

fn unmapped_approval(
    bot: &BotRecord,
    thread: &ThreadRecord,
    default: ApprovalMode,
) -> (ApprovalMode, bool) {
    let grant = bot.approval_grant.as_ref().filter(|grant| {
        let thread_only = grant.get("threadOnly").is_some_and(js::truthy);
        !(thread_only && grant.get("threadId") != Some(&Value::String(thread.thread_id.clone())))
    });
    let approval_mode = if nullish(&thread.approval_mode) {
        if thread.auto_approve.is_none() {
            bot.approval_mode.clone()
        } else {
            None
        }
    } else {
        thread.approval_mode.clone()
    };
    let auto_approve = if nullish(&thread.auto_approve) {
        &bot.auto_approve
    } else {
        &thread.auto_approve
    };
    let granted = grant.is_some_and(js::truthy);
    (
        approval_mode_for(
            &approval_mode,
            auto_approve,
            grant,
            &thread.thread_id,
            default,
        ),
        granted,
    )
}

fn approval_mode_for(
    approval_mode: &Field,
    auto_approve: &Field,
    grant: Option<&Value>,
    thread_id: &str,
    default: ApprovalMode,
) -> ApprovalMode {
    if let Some(grant) = grant.filter(|grant| js::truthy(grant)) {
        let other_thread = grant.get("threadOnly") == Some(&Value::Bool(true))
            && grant
                .get("threadId")
                .and_then(Value::as_str)
                .is_some_and(|granted| granted != thread_id);
        if !other_thread {
            return ApprovalMode::Ask;
        }
    }
    if let Some(mode) = approval_mode.as_ref().and_then(ApprovalMode::parse) {
        return mode;
    }
    if auto_approve == &Some(Value::Bool(true)) {
        return ApprovalMode::Auto;
    }
    if approval_mode.is_none() {
        default
    } else {
        ApprovalMode::Ask
    }
}

/// The thread's model selection, else the bot's, as `projectBotForTask` takes it; `None` when neither is set.
pub fn model_selection(
    bot: &BotRecord,
    thread: &ThreadRecord,
) -> Result<Option<ModelSelection>, &'static str> {
    let chosen = if nullish(&thread.model_selection) {
        &bot.model_selection
    } else {
        &thread.model_selection
    };
    let Some(selection) = chosen.as_ref().filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let text = |key: &str| {
        selection
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let (Some(instance_id), Some(model)) = (text("instanceId"), text("model")) else {
        return Err("a model selection names its instance and model");
    };
    let effort = match selection.get("effort") {
        None | Some(Value::Null) => None,
        Some(Value::String(effort)) => Some(effort.clone()),
        Some(_) => return Err("a model selection's effort is a string"),
    };
    Ok(Some(ModelSelection {
        instance_id,
        model,
        effort,
    }))
}

/// The thread's resume cursor for this instance; an empty one starts a new session, as the driver's truthiness check does.
pub fn resume_cursor<'a>(thread: &'a ThreadRecord, instance_id: &str) -> Option<&'a str> {
    thread
        .resume_cursors
        .get(instance_id)
        .and_then(Value::as_str)
        .filter(|cursor| !cursor.is_empty())
}
