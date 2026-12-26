//! One turn of a conversation with an engine that speaks the Agent Client Protocol on stdio. Pinned Node:
//! `server/drivers/acp/` (v0.1.213). See `verification/baselines/2026-12-25-a2-acp/README.md` for what is covered
//! and refused.
mod core;
mod env;
mod permission;
mod pi;
#[path = "codex/preview.rs"]
#[allow(dead_code)]
mod preview;
mod run;
mod spec;
#[cfg(test)]
mod tests;
#[path = "codex/text.rs"]
mod text;

mod engines {
    pub(super) mod cline;
    pub(super) mod command_code;
    pub(super) mod copilot;
    pub(super) mod custom;
    pub(super) mod devin;
    pub(super) mod droid;
    pub(super) mod gemini;
    pub(super) mod grok;
    pub(super) mod hermes;
    pub(super) mod kimi;
    pub(super) mod kiro;
    pub(super) mod minimax;
    pub(super) mod mistral;
    pub(super) mod omp;
    pub(super) mod opencode;
    pub(super) mod qoder;
    pub(super) mod qwen;
}

pub use crate::codex::{Decision, Respond};
use crate::engine::claude_invocation::Entries;
use run::Machine;
use serde_json::{Value, json};
use spec::Spec;
use std::{
    collections::HashSet,
    future::Future,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

const TURN_FIELDS: [&str; 18] = [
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
    "botId",
    "effort",
    "noEngineImages",
    "mentionTurn",
    "integrations",
    "images",
    "deniedNativeSkills",
    "recoveryText",
];

const ENGINES: [&Spec; 18] = [
    &engines::cline::SPEC,
    &engines::command_code::SPEC,
    &engines::copilot::SPEC,
    &engines::custom::SPEC,
    &engines::devin::SPEC,
    &engines::droid::SPEC,
    &engines::gemini::SPEC,
    &engines::grok::SPEC,
    &engines::hermes::SPEC,
    &engines::kimi::SPEC,
    &engines::kiro::SPEC,
    &engines::minimax::SPEC,
    &engines::mistral::SPEC,
    &engines::omp::SPEC,
    &engines::opencode::SPEC,
    &pi::SPEC,
    &engines::qoder::SPEC,
    &engines::qwen::SPEC,
];

/// One of the engines this driver runs, named by Node's driver kind.
#[derive(Clone, Copy)]
pub struct Engine(&'static Spec);

impl Engine {
    pub fn from_kind(kind: &str) -> Option<Self> {
        ENGINES
            .iter()
            .find(|spec| spec.kind == kind)
            .map(|spec| Self(spec))
    }

    pub fn kind(self) -> &'static str {
        self.0.kind
    }

    pub fn name(self) -> &'static str {
        self.0.name
    }

    pub fn takes_images(self) -> bool {
        self.0.images
    }

    pub fn all() -> impl Iterator<Item = Self> {
        ENGINES.iter().map(|spec| Self(spec))
    }
}

pub struct Host {
    pub instance_id: String,
    pub data_dir: PathBuf,
    pub home: PathBuf,
    pub env: Entries<String>,
    pub instance_env: Entries<String>,
    pub augmented_path: String,
    pub engine_tag: Option<String>,
    pub version: String,
    /// The saved usage-data setting; off sends each engine its telemetry opt-out.
    pub usage_data: bool,
    /// The MCP extension Pi is loaded with; without it Pi is refused.
    pub pi_extension: Option<PathBuf>,
    /// Security: an engine that runs some commands without asking is refused unless this is set.
    pub unasked_commands: bool,
}

pub struct Config {
    pub cli: Option<String>,
    pub workspace: Option<String>,
}

impl Config {
    /// The saved driver settings. A setting this driver would ignore with a different effect is refused whole.
    pub fn parse(text: &str) -> Result<Self, String> {
        let raw: Value = crate::json_input::from_str(text).map_err(|error| error.to_string())?;
        let Some(map) = raw.as_object() else {
            return Err("The engine settings must be an object.".into());
        };
        for key in ["authMode", "managed", "endpoint", "profileHome"] {
            if map.get(key).is_some_and(|value| !value.is_null()) {
                return Err(format!(
                    "The engine setting {key:?} is not supported by this driver yet."
                ));
            }
        }
        let string = |key: &str| {
            map.get(key)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        };
        Ok(Self {
            cli: string("cli"),
            workspace: string("workspace"),
        })
    }
}

/// One message to send. Fields this driver does not honor are refused whole.
#[derive(Clone, Debug, PartialEq)]
pub struct Turn {
    pub thread_id: String,
    /// Pi keeps one session folder for each bot and conversation.
    pub bot_id: Option<String>,
    pub text: String,
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub approval_mode: Option<String>,
    pub resume_cursor: Option<String>,
    pub system: Option<String>,
    pub effort: Option<String>,
    /// OpenMausBot's own MCP servers, as ACP's session takes them.
    pub mcp: Vec<Value>,
    pub recovery_text: Option<String>,
    /// The message's pictures as ACP image blocks, sent by the engines that take them.
    pub images: Vec<Value>,
    /// How many of the leading `images` are earlier messages', sent again.
    pub replayed_images: usize,
    /// The whole prompt of a session that resumed, in place of `system` and `text`.
    pub resumed_prompt: Option<String>,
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
        // These change what the engine is sent or may do, so anything but their empty value is refused.
        for key in [
            "ephemeral",
            "systemStable",
            "systemVolatile",
            "noEngineImages",
            "mentionTurn",
            "images",
            "deniedNativeSkills",
        ] {
            let empty = match map.get(key) {
                None | Some(Value::Null | Value::Bool(false)) => true,
                Some(Value::Array(items)) => items.is_empty(),
                Some(_) => false,
            };
            if !empty {
                return Err(format!(
                    "The turn field {key:?} is not supported by this driver yet."
                ));
            }
        }
        let string = |key: &str| -> Result<Option<String>, String> {
            match map.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(text)) => Ok(Some(text.clone())),
                Some(_) => Err(format!("The turn field {key:?} must be a string.")),
            }
        };
        let named = |key| Ok::<_, String>(string(key)?.filter(|value| !value.is_empty()));
        Ok(Self {
            thread_id: named("threadId")?.ok_or("A turn needs a threadId.")?,
            bot_id: named("botId")?,
            text: string("text")?.ok_or("A turn needs its text.")?,
            cwd: named("cwd")?,
            model: named("model")?,
            approval_mode: string("approvalMode")?,
            resume_cursor: named("resumeCursor")?,
            system: string("system")?,
            effort: named("effort")?,
            mcp: servers(map.get("integrations"))?,
            recovery_text: named("recoveryText")?,
            images: Vec::new(),
            replayed_images: 0,
            resumed_prompt: None,
        })
    }
}

/// Node mounts agents, then data. Every other integration needs a gate or proxy this driver does not have.
fn servers(integrations: Option<&Value>) -> Result<Vec<Value>, String> {
    let Some(integrations) = integrations.filter(|value| !value.is_null()) else {
        return Ok(Vec::new());
    };
    let Some(integrations) = integrations.as_object() else {
        return Err("The turn field \"integrations\" must be an object.".into());
    };
    if let Some((key, _)) = integrations
        .iter()
        .find(|(key, value)| !["agents", "data"].contains(&key.as_str()) && !value.is_null())
    {
        return Err(format!(
            "The turn integration {key:?} is not supported by this driver yet."
        ));
    }
    ["agents", "data"]
        .iter()
        .filter_map(|name| {
            let server = integrations.get(*name).filter(|value| !value.is_null())?;
            Some((*name, server))
        })
        .map(|(name, server)| {
            let bad = || format!("The MCP server {name:?} must have a command, args and env.");
            let command = server["command"].as_str().ok_or_else(bad)?;
            let args = server["args"]
                .as_array()
                .filter(|args| args.iter().all(Value::is_string))
                .ok_or_else(bad)?;
            let env = server["env"]
                .as_object()
                .ok_or_else(bad)?
                .iter()
                .map(|(key, value)| Some(json!({"name": key, "value": value.as_str()?})))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(bad)?;
            Ok(json!({"name": name, "command": command, "args": args, "env": env}))
        })
        .collect()
}

pub type Sink = Arc<dyn Fn(Value) + Send + Sync>;

enum Control {
    Interrupt(oneshot::Sender<()>),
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

    pub fn interrupt(&self) -> impl Future<Output = ()> + use<> {
        let (tx, rx) = oneshot::channel();
        let sent = self.control.send(Control::Interrupt(tx)).is_ok();
        async move {
            if sent {
                let _ = rx.await;
            }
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
    pub fn new(host: Host, engine: Engine, config: Config) -> Self {
        Self {
            shared: Arc::new(run::Shared::new(host, engine.0, config)),
        }
    }

    /// Starts a turn. Events go to `sink` in order, ending with `turn.completed`.
    pub async fn send_turn(&self, turn: Turn, sink: Sink) -> Result<Handle, String> {
        run::send_turn(&self.shared, turn, sink)
    }

    pub fn running(&self) -> HashSet<String> {
        self.shared.active_threads()
    }
}

/// The events and writes a turn makes of the lines an agent printed. For tests and fuzzing: no process is involved.
/// After each permission card `answer` is given to it.
#[doc(hidden)]
pub fn replay_output(
    engine: Engine,
    turn: Turn,
    lines: &str,
    answer: Option<Decision>,
) -> (Vec<Value>, Vec<Value>) {
    let setup = core::Setup {
        cwd: turn.cwd.clone().unwrap_or_else(|| "/work".to_owned()),
        mcp: turn.mcp.clone(),
        turn,
        env: Entries::default(),
        home: PathBuf::from("/nonexistent"),
        saved_model: None,
        version: "0.0.0".to_owned(),
        idle_ms: Duration::from_secs(900).as_millis() as u64,
    };
    let mut core: Box<dyn Machine> = if engine.kind() == pi::SPEC.kind {
        Box::new(pi::Pi::new(setup.turn, None))
    } else {
        Box::new(core::Core::new(engine.0, setup))
    };
    core.start(0);
    let (mut events, mut writes) = (Vec::new(), Vec::new());
    let mut lines = lines.lines();
    let mut now = 0;
    loop {
        let mut cards = Vec::new();
        for effect in core.take() {
            match effect {
                core::Out::Send(message) => writes.push(message),
                core::Out::Event(event) => {
                    if event["type"] == "request.opened" {
                        cards.extend(event["requestId"].as_str().map(str::to_owned));
                    }
                    events.push(event);
                }
                core::Out::Finished => {}
            }
        }
        if let Some(decision) = answer
            && !cards.is_empty()
        {
            for card in cards {
                core.respond(&card, decision, None, now);
            }
            continue;
        }
        let Some(line) = lines.next() else {
            break;
        };
        now += 1;
        if let Ok(message) = crate::json_input::from_str::<Value>(line) {
            core.message(message, now);
        }
    }
    (events, writes)
}
