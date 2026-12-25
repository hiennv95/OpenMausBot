//! One turn against a provider's HTTP API, for the engines pinned Node runs itself rather than through a CLI. The
//! driver keeps each conversation's sent history in memory, runs the tools, and asks the caller before any tool that
//! is not OpenMausBot's own agents server.
mod announce;
mod ask;
mod drivers;
#[path = "../codex/errors.rs"]
#[allow(dead_code)]
mod errors;
mod http;
mod mask;
mod mcp;
#[path = "../codex/preview.rs"]
#[allow(dead_code)]
mod preview;
mod protocol;
mod provider;
mod repeat;
mod replay;
mod reply;
mod run;
mod sse;
#[cfg(test)]
mod tests;
#[path = "../codex/text.rs"]
mod text;
mod tools;

pub use self::drivers::Drivers;
pub use self::provider::Engine;
pub use self::tools::Servers;
pub use crate::codex::{Decision, Respond, Stdio, SteerOutcome};
use crate::engine::claude_invocation::Entries;
use replay::Said;
use serde_json::{Map, Value};
use std::{collections::HashSet, future::Future, path::PathBuf, sync::Arc};
use tokio::sync::{mpsc, oneshot};

pub type Sink = Arc<dyn Fn(Value) + Send + Sync>;

pub struct Host {
    pub instance_id: String,
    pub home: PathBuf,
    pub env: Entries<String>,
    pub instance_env: Entries<String>,
    /// The `PATH` tool servers are started with.
    pub augmented_path: String,
    /// `maxTurnToolCalls` of `config.json`.
    pub max_turn_tool_calls: Option<usize>,
}

/// The saved driver settings of one instance.
#[derive(Clone, Debug, Default)]
pub struct Config(Map<String, Value>);

impl Config {
    /// A setting this driver would ignore with a different effect is refused whole.
    pub fn parse(text: &str) -> Result<Self, String> {
        let raw: Value = crate::json_input::from_str(text).map_err(|error| error.to_string())?;
        let Value::Object(map) = raw else {
            return Err("The engine settings must be an object.".into());
        };
        if let Some(key) = ["customHeaders", "managed", "authMode", "endpoint"]
            .into_iter()
            .find(|key| map.get(*key).is_some_and(|value| !value.is_null()))
        {
            return Err(format!(
                "The engine setting {key:?} is not supported by this driver yet."
            ));
        }
        Ok(Self(map))
    }
}

/// One message to send. Fields this driver does not honor are refused whole.
#[derive(Clone, Debug)]
pub struct Turn {
    thread_id: String,
    bot_id: Option<String>,
    text: String,
    model: Option<String>,
    approval_mode: Option<String>,
    system: Option<String>,
    variant: Option<String>,
    transcript: Vec<Said>,
    servers: Servers,
}

const TURN_FIELDS: [&str; 20] = [
    "threadId",
    "botId",
    "text",
    "cwd",
    "model",
    "approvalMode",
    "system",
    "variant",
    "transcript",
    "integrations",
    "resumeCursor",
    "recoveryText",
    "noEngineImages",
    "mentionTurn",
    "deniedNativeSkills",
    "images",
    "systemStable",
    "systemVolatile",
    "ephemeral",
    "toolScope",
];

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
        // These change what the model is sent or may do, so anything but their empty value is refused.
        for key in [
            "images",
            "systemStable",
            "systemVolatile",
            "ephemeral",
            "toolScope",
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
        let transcript = match map.get("transcript") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(entries)) => entries
                .iter()
                .map(|entry| {
                    let role = match entry["role"].as_str()? {
                        "user" => "user",
                        "assistant" => "assistant",
                        _ => return None,
                    };
                    let text = entry["text"].as_str()?.to_owned();
                    Some(Said { role, text })
                })
                .collect::<Option<_>>()
                .ok_or("The turn transcript entries need a role and a text.")?,
            Some(_) => return Err("The turn field \"transcript\" must be a list.".into()),
        };
        Ok(Self {
            thread_id: named("threadId")?.ok_or("A turn needs a threadId.")?,
            bot_id: named("botId")?,
            text: string("text")?.ok_or("A turn needs its text.")?,
            model: named("model")?,
            approval_mode: string("approvalMode")?,
            system: string("system")?,
            variant: named("variant")?,
            transcript,
            servers: servers(map.get("integrations"))?,
        })
    }
}

fn stdio(name: &str, server: &Value) -> Result<Stdio, String> {
    let bad = || format!("The MCP server {name:?} must have a command, args and env, over stdio.");
    let map = server.as_object().ok_or_else(bad)?;
    if map
        .keys()
        .any(|key| !["command", "args", "env", "type"].contains(&key.as_str()))
        || map.get("type").is_some_and(|kind| kind != "stdio")
    {
        return Err(bad());
    }
    let command = server["command"].as_str().ok_or_else(bad)?.to_owned();
    let args = match map.get("args") {
        None => Vec::new(),
        Some(args) => args
            .as_array()
            .and_then(|args| {
                args.iter()
                    .map(|arg| arg.as_str().map(str::to_owned))
                    .collect()
            })
            .ok_or_else(bad)?,
    };
    let env = match map.get("env") {
        None => Vec::new(),
        Some(env) => env
            .as_object()
            .and_then(|env| {
                env.iter()
                    .map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
                    .collect()
            })
            .ok_or_else(bad)?,
    };
    Ok(Stdio { command, args, env })
}

/// Node's other integrations need a gate or proxy this driver does not have.
fn servers(integrations: Option<&Value>) -> Result<Servers, String> {
    let mut servers = Servers::default();
    let Some(integrations) = integrations.filter(|value| !value.is_null()) else {
        return Ok(servers);
    };
    let Some(integrations) = integrations.as_object() else {
        return Err("The turn field \"integrations\" must be an object.".into());
    };
    for (key, value) in integrations {
        match key.as_str() {
            _ if value.is_null() => {}
            "agents" => servers.agents = Some(stdio(key, value)?),
            "data" => servers.data = Some(stdio(key, value)?),
            "custom" => {
                let custom = value
                    .as_object()
                    .ok_or("The custom MCP servers must be an object.")?;
                for (name, server) in custom {
                    servers.custom.push((name.clone(), stdio(name, server)?));
                }
            }
            _ => {
                return Err(format!(
                    "The turn integration {key:?} is not supported by this driver yet."
                ));
            }
        }
    }
    Ok(servers)
}

/// A running turn. Dropping it does not stop the turn, and denies any card left open.
pub struct Handle {
    pub turn_id: String,
    control: mpsc::UnboundedSender<run::Control>,
    done: oneshot::Receiver<()>,
}

impl Handle {
    pub fn interrupt(&self) -> impl Future<Output = ()> + use<> {
        let (tx, rx) = oneshot::channel();
        let sent = self.control.send(run::Control::Interrupt(tx)).is_ok();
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
        let sent = self
            .control
            .send(run::Control::Respond {
                request_id: request_id.to_owned(),
                decision,
                message: message.map(str::to_owned),
                tx,
            })
            .is_ok();
        async move {
            if !sent {
                return Respond::Unavailable;
            }
            rx.await.unwrap_or(Respond::Unavailable)
        }
    }

    /// Words for the running turn, which reads them before its next request.
    pub fn steer(&self, text: &str) -> impl Future<Output = SteerOutcome> + use<> {
        let (tx, rx) = oneshot::channel();
        let sent = self
            .control
            .send(run::Control::Steer(text.to_owned(), tx))
            .is_ok();
        async move {
            if !sent {
                return SteerOutcome::Refused;
            }
            rx.await.unwrap_or(SteerOutcome::Refused)
        }
    }

    /// Resolves once the turn's last event was emitted and its tool servers are gone.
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
            shared: Arc::new(run::Shared::new(host, engine, config)),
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

/// What a provider's streamed bytes, cut into `chunk` sized reads, are read as. For fuzzing: no connection is made.
#[doc(hidden)]
pub fn replay_stream(bytes: &[u8], chunk: usize, responses: bool) -> Result<(), String> {
    let reading = reply::Reading {
        reasoning: true,
        chunked_content: true,
    };
    let fail = |status: u16, body: &str| protocol::http_fault("upstream", status, body, true);
    let mut deltas = |_: &str, _: bool| {};
    let mut chat = reply::ChatStream::new(reading);
    let mut other = reply::ResponsesStream::new(reading);
    let mut read = || {
        for part in bytes.chunks(chunk.max(1)) {
            let done = if responses {
                other.push(part, &mut deltas, &fail)?
            } else {
                chat.push(part, &mut deltas, &fail)?
            };
            if done {
                return Ok(());
            }
        }
        if responses {
            other.end(&mut deltas, &fail)
        } else {
            chat.end(&mut deltas, &fail)
        }
    };
    let ended: Result<(), protocol::Fault> = read();
    ended
        .and_then(|()| {
            if responses {
                other.finish()
            } else {
                chat.finish(false)
            }
        })
        .map(drop)
        .map_err(|fault| fault.message)
}
