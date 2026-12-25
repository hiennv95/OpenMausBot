//! The Codex app-server driver: one turn of a conversation over `codex app-server`, speaking JSON-RPC on stdio.
//! Pinned Node: `server/drivers/codex.ts` (v0.1.213). See `verification/baselines/2026-12-25-codex-driver/README.md`
//! for what this driver covers and what it refuses.
mod args;
mod ask;
mod compact;
mod core;
mod elicitation;
mod errors;
mod home;
pub(crate) mod images;
mod instructions;
mod json;
mod login;
mod mcp;
mod preview;
mod progress;
mod recovery;
mod rollout;
mod run;
mod skills;
#[cfg(test)]
mod tests;
mod text;
mod warm;

pub use self::compact::compact;
pub use self::core::{Decision, Respond, SteerOutcome};
pub use self::images::Image;
pub use self::mcp::{Harness, Stdio};
pub use self::skills::Denied;
pub use self::warm::{Held, Warm, box_bytes};
use crate::engine::claude_invocation::Entries;
use serde_json::Value;
pub use std::future::Future;
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

const TURN_FIELDS: [&str; 19] = [
    "threadId",
    "text",
    "cwd",
    "model",
    "approvalMode",
    "resumeCursor",
    "ephemeral",
    "system",
    "systemStable",
    "systemVolatile",
    "systemRoster",
    "systemStableLayout",
    "effort",
    "noEngineImages",
    "mentionTurn",
    "integrations",
    "images",
    "deniedNativeSkills",
    "recoveryText",
];

/// What the server around the driver knows: where its data lives and the environment a Codex process starts from.
pub struct Host {
    pub instance_id: String,
    pub data_dir: PathBuf,
    pub home: PathBuf,
    pub env: Entries<String>,
    pub instance_env: Entries<String>,
    pub augmented_path: String,
    pub engine_tag: Option<String>,
    pub version: String,
    /// Whether this server's usage-limit words set OpenAI's limit apart from the product's plan (`setNoticePlan`).
    pub notice_plan: bool,
    /// Whether a Team Cloud's engine homes are active: Codex's home is then theirs and is not linked.
    pub team_cloud: bool,
    pub timing: Timing,
}

#[derive(Clone, Copy)]
pub struct Timing {
    pub retry_scale: f64,
    pub interrupt_grace: Duration,
    pub steer_timeout: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            retry_scale: 1.0,
            interrupt_grace: Duration::from_millis(750),
            steer_timeout: Duration::from_secs(10),
        }
    }
}

pub struct Config {
    pub cli: String,
    pub full_auto: bool,
}

impl Config {
    /// The saved driver settings. A sign-in mode other than Codex's own is refused whole.
    pub fn parse(text: &str) -> Result<Self, String> {
        let raw: Value = crate::json_input::from_str(text).map_err(|error| error.to_string())?;
        let Some(map) = raw.as_object() else {
            return Err("The Codex settings must be an object.".into());
        };
        for key in ["authMode", "managed", "endpoint"] {
            if map.get(key).is_some_and(|value| !value.is_null()) {
                return Err(format!(
                    "The Codex setting {key:?} is not supported by this driver yet."
                ));
            }
        }
        Ok(Self {
            cli: map
                .get("cli")
                .and_then(Value::as_str)
                .unwrap_or("codex")
                .to_owned(),
            full_auto: map.get("fullAuto") == Some(&Value::Bool(true)),
        })
    }
}

/// One message to send, as the server hands it over. Fields this driver does not honor are refused whole.
#[derive(Debug, PartialEq)]
pub struct Turn {
    pub thread_id: String,
    pub text: String,
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub approval_mode: Option<String>,
    pub resume_cursor: Option<String>,
    pub ephemeral: bool,
    pub system: Option<String>,
    /// A split prompt: the stable half is the thread's developer block, the volatile half rides in the turn when it changed.
    pub system_stable: Option<String>,
    pub system_volatile: Option<String>,
    pub system_roster: Option<String>,
    pub system_layout: Option<instructions::Layout>,
    pub mention_turn: bool,
    pub effort: Option<String>,
    pub no_engine_images: bool,
    /// The person's own stdio MCP servers, mounted for this turn.
    pub custom_mcp: Vec<(String, Stdio)>,
    /// OpenMausBot's own servers (agents, data, phone), mounted on the app-server's command line.
    pub harness_mcp: Vec<Harness>,
    pub images: Vec<Image>,
    pub denied_skills: Denied,
    pub recovery_text: Option<String>,
}

impl Turn {
    pub fn parse(text: &str) -> Result<Self, String> {
        let raw: Value = crate::json_input::from_str(text).map_err(|error| error.to_string())?;
        let Some(map) = raw.as_object() else {
            return Err("A turn must be an object.".into());
        };
        if let Some(key) = map.keys().find(|key| !TURN_FIELDS.contains(&key.as_str())) {
            return Err(format!(
                "The turn field {key:?} is not supported by this driver yet."
            ));
        }
        let string = |key: &str| -> Result<Option<String>, String> {
            match map.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(text)) => Ok(Some(text.clone())),
                Some(_) => Err(format!("The turn field {key:?} must be a string.")),
            }
        };
        let flag = |key: &str| -> Result<bool, String> {
            match map.get(key) {
                None | Some(Value::Null) => Ok(false),
                Some(Value::Bool(flag)) => Ok(*flag),
                Some(_) => Err(format!("The turn field {key:?} must be true or false.")),
            }
        };
        Ok(Self {
            thread_id: string("threadId")?
                .filter(|id| !id.is_empty())
                .ok_or("A turn needs a threadId.")?,
            text: string("text")?.ok_or("A turn needs its text.")?,
            cwd: string("cwd")?,
            model: string("model")?,
            approval_mode: string("approvalMode")?,
            resume_cursor: string("resumeCursor")?,
            ephemeral: flag("ephemeral")?,
            system: string("system")?,
            system_stable: string("systemStable")?,
            system_volatile: string("systemVolatile")?,
            system_roster: string("systemRoster")?,
            system_layout: layout(map.get("systemStableLayout"))?,
            mention_turn: flag("mentionTurn")?,
            effort: string("effort")?,
            no_engine_images: flag("noEngineImages")?,
            custom_mcp: custom_mcp(map.get("integrations"))?,
            harness_mcp: harness_mcp(map.get("integrations"))?,
            images: turn_images(map.get("images"))?,
            denied_skills: denied_skills(map.get("deniedNativeSkills"))?,
            recovery_text: string("recoveryText")?,
        })
    }
}

pub type Sink = Arc<dyn Fn(Value) + Send + Sync>;

enum Control {
    Interrupt(oneshot::Sender<()>),
    Steer(String, oneshot::Sender<SteerOutcome>),
    Respond {
        request_id: String,
        decision: Decision,
        message: Option<String>,
        tx: oneshot::Sender<Respond>,
    },
}

/// A running turn. Dropping it does not stop the turn; `interrupt` does.
pub struct Handle {
    pub turn_id: String,
    control: mpsc::UnboundedSender<Control>,
    pid: Arc<Mutex<Option<u32>>>,
    done: oneshot::Receiver<()>,
}

impl Handle {
    pub fn pid(&self) -> Option<u32> {
        *self
            .pid
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The request is queued when this is called, so a caller inside the event sink acts before the next line is read.
    pub fn interrupt(&self) -> impl Future<Output = ()> + use<> {
        let (tx, rx) = oneshot::channel();
        let sent = self.control.send(Control::Interrupt(tx)).is_ok();
        async move {
            if sent {
                let _ = rx.await;
            }
        }
    }

    pub fn steer(&self, text: &str) -> impl Future<Output = SteerOutcome> + use<> {
        let (tx, rx) = oneshot::channel();
        let sent = self
            .control
            .send(Control::Steer(text.to_owned(), tx))
            .is_ok();
        async move {
            if !sent {
                return SteerOutcome::Refused;
            }
            rx.await.unwrap_or(SteerOutcome::Refused)
        }
    }

    /// The caller's explicit answer to a request the turn opened; nothing else ever allows an action.
    pub fn respond(
        &self,
        request_id: &str,
        decision: Decision,
        message: Option<&str>,
    ) -> impl Future<Output = Respond> + use<> {
        let (tx, rx) = oneshot::channel();
        let control = Control::Respond {
            request_id: request_id.to_owned(),
            decision,
            message: message.map(str::to_owned),
            tx,
        };
        let sent = self.control.send(control).is_ok();
        async move {
            if !sent {
                return Respond::Unavailable;
            }
            rx.await.unwrap_or(Respond::Unavailable)
        }
    }

    /// Resolves once the turn's last event was emitted and its process is gone.
    pub async fn join(self) {
        let _ = self.done.await;
    }
}

pub struct Driver {
    shared: Arc<run::Shared>,
}

impl Driver {
    pub fn new(host: Host, config: Config) -> Self {
        Self {
            shared: Arc::new(run::Shared::new(host, config)),
        }
    }

    /// Keeps a completed turn's app-server for the conversation's next turn.
    pub fn keeping(mut self, warm: Arc<Warm>) -> Self {
        if let Some(shared) = Arc::get_mut(&mut self.shared) {
            shared.keep_in(warm);
        }
        self
    }

    /// Starts a turn. Events go to `sink` in order, ending with `turn.completed`.
    pub async fn send_turn(&self, turn: Turn, sink: Sink) -> Result<Handle, String> {
        run::send_turn(&self.shared, turn, sink).await
    }

    pub fn running(&self) -> HashSet<String> {
        self.shared.active_threads()
    }
}

/// The events and replies a turn makes of the lines an app-server printed, with a native turn already started.
/// For tests and fuzzing: no process is involved.
#[doc(hidden)]
pub fn replay_output(lines: &str, own_route: bool) -> (Vec<Value>, Vec<Value>) {
    let route = if own_route {
        errors::Route::Own
    } else {
        errors::Route::Other
    };
    let mut ids = 0u32;
    let mut core = core::Core::new(
        route,
        None,
        "ask",
        Duration::from_secs(10),
        true,
        Box::new(move || {
            ids += 1;
            format!("id-{ids}")
        }),
    );
    core.codex_thread_id = Some("thread".into());
    core.codex_turn_id = Some("turn".into());
    let now = std::time::Instant::now();
    for line in lines.lines() {
        core.on_line(line, now);
    }
    let (mut events, mut writes) = (Vec::new(), Vec::new());
    for effect in std::mem::take(&mut core.effects) {
        match effect {
            core::Effect::Emit(fields) => events.push(Value::Object(fields)),
            core::Effect::Write(message) => writes.push(message),
        }
    }
    (events, writes)
}

const HARNESS: [&str; 3] = ["agents", "data", "phone"];

fn integrations_of(
    integrations: Option<&Value>,
) -> Result<Option<&serde_json::Map<String, Value>>, String> {
    let Some(integrations) = integrations.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let Some(integrations) = integrations.as_object() else {
        return Err("The turn field \"integrations\" must be an object.".into());
    };
    if let Some(key) = integrations
        .iter()
        .find(|(key, value)| {
            *key != "custom" && !HARNESS.contains(&key.as_str()) && !value.is_null()
        })
        .map(|(key, _)| key)
    {
        return Err(format!(
            "The turn integration {key:?} is not supported by this driver yet."
        ));
    }
    Ok(Some(integrations))
}

fn stdio(name: &str, server: &Value) -> Result<Stdio, String> {
    let bad = || format!("The MCP server {name:?} must have a command, args and env.");
    let strings = |value: &Value| -> Option<Vec<String>> {
        value
            .as_array()?
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect()
    };
    let command = server["command"].as_str().ok_or_else(bad)?.to_owned();
    let args = strings(&server["args"]).ok_or_else(bad)?;
    let env = server["env"]
        .as_object()
        .ok_or_else(bad)?
        .iter()
        .map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(bad)?;
    Ok(Stdio { command, args, env })
}

/// Node mounts these on the command line, in this order: agents, data, then the phone last.
fn harness_mcp(integrations: Option<&Value>) -> Result<Vec<Harness>, String> {
    let Some(integrations) = integrations_of(integrations)? else {
        return Ok(Vec::new());
    };
    HARNESS
        .iter()
        .filter_map(|key| {
            Some((
                *key,
                integrations.get(*key).filter(|value| !value.is_null())?,
            ))
        })
        .map(|(key, server)| {
            Ok(match key {
                "agents" => Harness {
                    name: "agents",
                    approval: "approve",
                    timeout: Some(960),
                    server: stdio(key, server)?,
                },
                "data" => Harness {
                    name: "data",
                    approval: "auto",
                    timeout: None,
                    server: stdio(key, server)?,
                },
                _ => Harness {
                    name: "openmausbot_phone",
                    approval: "auto",
                    timeout: None,
                    server: stdio(key, server)?,
                },
            })
        })
        .collect()
}

fn custom_mcp(integrations: Option<&Value>) -> Result<Vec<(String, Stdio)>, String> {
    let Some(custom) = integrations_of(integrations)?
        .and_then(|integrations| integrations.get("custom"))
        .filter(|value| !value.is_null())
    else {
        return Ok(Vec::new());
    };
    let Some(custom) = custom.as_object() else {
        return Err("The turn field \"integrations.custom\" must be an object.".into());
    };
    custom
        .iter()
        .map(|(name, server)| {
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') || name.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!("The MCP server name {name:?} is not supported by this driver yet."));
            }
            if server.get("url").is_some() {
                return Err(format!("The MCP server {name:?} is a URL server, which needs OpenMausBot's remote proxy; this driver does not mount those yet."));
            }
            Ok((name.clone(), stdio(name, server)?))
        })
        .collect()
}

fn layout(value: Option<&Value>) -> Result<Option<instructions::Layout>, String> {
    let bad = || "The turn field \"systemStableLayout\" must list [id, length, label].".to_owned();
    let Some(list) = value.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    list.as_array()
        .ok_or_else(bad)?
        .iter()
        .map(|entry| {
            let entry = entry.as_array().ok_or_else(bad)?;
            let length = entry
                .get(1)
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(bad)?;
            Ok((
                entry
                    .first()
                    .and_then(Value::as_str)
                    .ok_or_else(bad)?
                    .to_owned(),
                length,
                entry.get(2).and_then(Value::as_str).map(str::to_owned),
            ))
        })
        .collect::<Result<_, String>>()
        .map(Some)
}

pub(crate) fn turn_images(value: Option<&Value>) -> Result<Vec<Image>, String> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(list)) => list.iter().map(Image::parse).collect(),
        Some(_) => Err("The turn field \"images\" must be a list.".into()),
    }
}

fn denied_skills(value: Option<&Value>) -> Result<Denied, String> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(Denied::default());
    };
    let list = |key: &str| -> Result<Vec<String>, String> {
        match &value[key] {
            Value::Null => Ok(Vec::new()),
            Value::Array(items) => items
                .iter()
                .map(|item| item.as_str().map(str::to_owned))
                .collect::<Option<_>>()
                .ok_or_else(|| format!("The denied skill {key} must be strings.")),
            _ => Err(format!("The denied skill {key} must be a list.")),
        }
    };
    let denied = Denied {
        names: list("names")?,
        origins: list("origins")?,
    };
    denied.check()?;
    Ok(denied)
}
