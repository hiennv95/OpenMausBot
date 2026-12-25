//! The MCP tools of one turn, and which of them ask. Pinned Node: `mountChatTools` in `chat-mcp-tools.ts`.
//!
//! Security invariant: every tool but OpenMausBot's own agents server asks, as in Node; which server is the agents one
//! is decided by where the turn put it, never by a name.
use super::mcp::{Client, REQUEST_TIMED_OUT};
use super::text::{slice_utf16, utf16_len};
use crate::codex::Stdio;
use crate::engine::claude_invocation::Entries;
use serde_json::{Value, json};
use std::{collections::HashMap, time::Duration};

const STARTUP: Duration = Duration::from_secs(8);
const CLOUD_STARTUP: Duration = Duration::from_secs(30);
const AGENTS_STARTUP: Duration = Duration::from_secs(20);
const STARTS_AT_ONCE: usize = 8;
const MAX_CUSTOM_SERVERS: usize = 100;
const SCHEMA_BYTES: usize = 64 * 1024;
const CATALOG_BYTES: usize = 1024 * 1024;
const OUTPUT_BYTES: usize = 50 * 1024;
const LISTED_CHARS_MAX: u64 = 100_000;
const SCREENSHOT_NOTE: &str = "[Screenshot not shown: this model cannot see images. Read the page with a snapshot or a text tool instead.]";

/// The servers a turn mounts, in Node's order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Servers {
    pub agents: Option<Stdio>,
    pub data: Option<Stdio>,
    /// The person's own stdio servers.
    pub custom: Vec<(String, Stdio)>,
}

impl Servers {
    pub(super) fn all(&self) -> Vec<(&str, &Stdio, Origin)> {
        let built_in = [
            ("agents", &self.agents, Origin::Agents),
            ("data", &self.data, Origin::BuiltIn),
        ]
        .into_iter()
        .filter_map(|(name, server, origin)| Some((name, server.as_ref()?, origin)));
        let custom = self
            .custom
            .iter()
            .map(|(name, server)| (name.as_str(), server, Origin::Custom));
        built_in.chain(custom).collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin {
    /// OpenMausBot's own agents server: the turn cannot run without it, and Node shows no card for its tools.
    Agents,
    BuiltIn,
    Custom,
}

struct Registered {
    client: usize,
    server: String,
    tool: String,
    origin: Origin,
    read_only: bool,
}

/// How a call is shown and whether it asks.
pub(super) struct View {
    pub title: String,
    /// `mcp__<server>__<tool>`.
    pub permission_tool: String,
    pub ask: bool,
}

pub(super) struct Outcome {
    pub ok: bool,
    pub text: String,
}

#[derive(Default)]
pub(super) struct Session {
    pub definitions: Vec<Value>,
    registered: HashMap<String, Registered>,
    clients: Vec<Client>,
    /// A line for the person about each server left out.
    pub notices: Vec<String>,
}

pub(super) struct Mount<'a> {
    pub env: &'a Entries<String>,
    pub computer_use: bool,
    pub tool_limit: Option<usize>,
    pub context_window: Option<u64>,
}

/// `chatToolName`.
fn tool_name(server: &str, tool: &str) -> String {
    let mut name = String::new();
    let mut gap = false;
    for c in format!("{server}_{tool}").to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' {
            if gap {
                name.push('_');
                gap = false;
            }
            name.push(c);
        } else {
            gap = true;
        }
    }
    if gap {
        name.push('_');
    }
    let name: String = name.trim_matches('_').chars().take(64).collect();
    if name.is_empty() {
        "mcp_tool".into()
    } else {
        name
    }
}

/// `modelContextWindow`, without the locally injected windows.
fn model_window(model: &str) -> Option<u64> {
    let id = model.to_lowercase();
    let exact = [
        "claude-opus-5",
        "claude-opus-5-5",
        "claude-opus-5.5",
        "claude-sonnet-5",
        "claude-sonnet-5-5",
        "claude-sonnet-5.5",
        "claude-fable-5-2",
        "claude-fable-5.2",
    ];
    if exact.iter().any(|slug| {
        id.strip_suffix(slug)
            .is_some_and(|before| before.is_empty() || before.ends_with(['/', '.']))
    }) {
        return Some(1_000_000);
    }
    let family = ["opus", "sonnet", "haiku", "fable"].iter().any(|name| {
        id.strip_prefix(name)
            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'))
    });
    if id.contains("claude") || family {
        let large = ["[1m]", "-1m", "1m-context"]
            .iter()
            .any(|mark| id.contains(mark));
        return Some(if large { 1_000_000 } else { 200_000 });
    }
    if ["gpt-5", "o3", "o4", "codex"]
        .iter()
        .any(|p| id.starts_with(p))
    {
        return Some(272_000);
    }
    if id.starts_with("gpt-4.1") || id.contains("gemini") {
        return Some(1_000_000);
    }
    if id == "grok-4.7" {
        return Some(500_000);
    }
    id.starts_with("grok").then_some(256_000)
}

pub(super) fn window_of(known: Option<u64>, model: &str) -> u64 {
    known.or_else(|| model_window(model)).unwrap_or(128_000)
}

/// The tools a server listed, or why none of them can be taken.
fn checked(tools: &[Value]) -> Result<(), String> {
    let mut names = std::collections::HashSet::new();
    for tool in tools {
        let named = tool["name"]
            .as_str()
            .filter(|name| !name.trim().is_empty() && names.insert(name.to_string()));
        if named.is_none() {
            return Err("MCP server advertised an invalid or duplicate tool name".into());
        }
        if tool["inputSchema"]["type"] != "object" {
            return Err("MCP tools require an object input schema".into());
        }
        if tool["inputSchema"].to_string().len() > SCHEMA_BYTES {
            return Err("MCP tool schema exceeds the 64KB limit".into());
        }
    }
    Ok(())
}

fn definition(name: &str, tool: &Value, computer_use: bool) -> Value {
    let mut parameters = tool["inputSchema"].as_object().cloned().unwrap_or_default();
    let mut constraints = serde_json::Map::new();
    if computer_use {
        for key in ["anyOf", "oneOf", "allOf", "not"] {
            if let Some(value) = parameters.shift_remove(key) {
                constraints.insert(key.into(), value);
            }
        }
    }
    let mut description = tool["description"]
        .as_str()
        .unwrap_or("Configured MCP tool")
        .to_owned();
    if !constraints.is_empty() {
        description.push_str(" Additional argument constraints (validated before execution): ");
        description.push_str(&Value::Object(constraints).to_string());
    }
    json!({"type": "function", "function": {"name": name, "description": description, "parameters": parameters}})
}

impl Session {
    pub async fn mount(servers: &Servers, mount: Mount<'_>) -> Result<Self, String> {
        let list = servers.all();
        if servers.custom.len() > MAX_CUSTOM_SERVERS {
            return Err(format!(
                "MCP server count exceeds the {MAX_CUSTOM_SERVERS}-server limit"
            ));
        }
        let frame_bytes = if mount.computer_use {
            32 * 1024 * 1024
        } else {
            2 * 1024 * 1024
        };
        let cloud = mount
            .env
            .get("OMB_CLOUD_ROLE")
            .is_some_and(|role| role == "home" || role == "team");
        let base = if cloud { CLOUD_STARTUP } else { STARTUP };
        let mut started = Vec::new();
        for group in list.chunks(STARTS_AT_ONCE) {
            let starts = group.iter().map(|(_, server, origin)| async move {
                let mut client = Client::spawn(server, mount.env, frame_bytes)?;
                let budget = if *origin == Origin::Agents {
                    base.max(AGENTS_STARTUP)
                } else {
                    base
                };
                let tools = client.tools(budget).await?;
                Ok::<_, String>((client, tools))
            });
            started.extend(futures_util::future::join_all(starts).await);
        }
        let mut session = Self::default();
        let mut offered = Vec::new();
        let mut failure = None;
        for ((name, _, origin), result) in list.into_iter().zip(started) {
            let result = result.and_then(|(client, tools)| {
                let client_at = session.clients.len();
                session.clients.push(client);
                checked(&tools)?;
                Ok((client_at, tools))
            });
            match result {
                Ok((client, tools)) => offered.push((name.to_owned(), origin, client, tools)),
                Err(reason) if origin == Origin::Agents => {
                    failure.get_or_insert(format!("MCP server \"{name}\" didn't start: {reason}"));
                }
                Err(reason) => session.notices.push(format!(
                    "MCP server \"{name}\" was skipped for this turn: {reason}"
                )),
            }
        }
        if failure.is_none() {
            failure = session.register(&offered, &mount).err();
        }
        match failure {
            Some(failure) => {
                session.close().await;
                Err(failure)
            }
            None => Ok(session),
        }
    }

    fn register(
        &mut self,
        offered: &[(String, Origin, usize, Vec<Value>)],
        mount: &Mount<'_>,
    ) -> Result<(), String> {
        let count: usize = offered.iter().map(|(.., tools)| tools.len()).sum();
        let extra: u64 = offered
            .iter()
            .filter(|(_, origin, ..)| *origin != Origin::Agents)
            .flat_map(|(.., tools)| tools)
            .map(|tool| utf16_len(&tool.to_string()) as u64)
            .sum();
        let share = LISTED_CHARS_MAX.min(mount.context_window.unwrap_or(128_000) * 4 / 10);
        // One place is kept for ask_user. Past either limit Node searches tools, which this driver cannot.
        if mount.tool_limit.is_some_and(|limit| count > limit - 1) || extra > share {
            return Err(
                "This turn's tools need Node's tool search, which this driver does not have yet."
                    .into(),
            );
        }
        for (server, origin, client, tools) in offered {
            for tool in tools {
                let original = tool["name"].as_str().unwrap_or_default();
                let base = tool_name(server, original);
                let mut name = base.clone();
                let mut index = 2;
                while self.registered.contains_key(&name) {
                    let suffix = format!("_{index}");
                    name = format!("{}{suffix}", slice_utf16(&base, 64 - suffix.len()));
                    index += 1;
                }
                self.definitions
                    .push(definition(&name, tool, mount.computer_use));
                self.registered.insert(
                    name,
                    Registered {
                        client: *client,
                        server: server.clone(),
                        tool: original.to_owned(),
                        origin: *origin,
                        read_only: tool["annotations"]["readOnlyHint"] == true,
                    },
                );
            }
            if json!(self.definitions).to_string().len() > CATALOG_BYTES {
                return Err("MCP tool catalog exceeds the 1MB limit".into());
            }
        }
        Ok(())
    }

    pub fn view(&self, name: &str) -> Option<View> {
        let tool = self.registered.get(name)?;
        Some(View {
            title: name.to_owned(),
            permission_tool: format!("mcp__{}__{}", tool.server, tool.tool),
            ask: tool.origin != Origin::Agents,
        })
    }

    pub async fn close(&mut self) {
        for client in &mut self.clients {
            client.close().await;
        }
    }

    /// `Err` ends the turn: a server it cannot go on without failed.
    pub async fn execute(
        &mut self,
        name: &str,
        args: &Value,
        mount_computer_use: bool,
        within: Duration,
    ) -> Result<Outcome, String> {
        let Some(tool) = self.registered.get(name) else {
            return Ok(Outcome {
                ok: false,
                text: "The requested tool was not advertised for this turn".into(),
            });
        };
        let (server, required, read_only, at) = (
            tool.server.clone(),
            tool.origin == Origin::Agents,
            tool.read_only,
            tool.client,
        );
        let params = json!({"name": tool.tool, "arguments": args});
        let called = self.clients[at]
            .call("tools/call", params, within, true, read_only, false)
            .await;
        let (reason, refused) = match called {
            Ok(result) => match content(&result, mount_computer_use) {
                Ok(outcome) => return Ok(outcome),
                Err(reason) => (reason, false),
            },
            Err(error) => (error.message, error.refused),
        };
        if read_only && !required && reason == REQUEST_TIMED_OUT {
            return Ok(Outcome {
                ok: false,
                text: format!(
                    "{reason} The MCP server \"{server}\" advertises that tool as read-only, but the call's outcome was not confirmed: check the state it would have changed before trying again."
                ),
            });
        }
        if required {
            self.close().await;
            return Err(reason);
        }
        if refused {
            return Ok(Outcome {
                ok: false,
                text: format!("{reason} That was the MCP server \"{server}\"."),
            });
        }
        self.clients[at].close().await;
        Ok(Outcome {
            ok: false,
            text: format!(
                "{reason} That was the MCP server \"{server}\". It is stopped for the rest of this turn; your other tools still work."
            ),
        })
    }
}

fn bounded(value: String) -> String {
    if value.len() <= OUTPUT_BYTES {
        return value;
    }
    let mut end = OUTPUT_BYTES;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[MCP result truncated at 50KB; request less output.]",
        &value[..end]
    )
}

/// A tool result as the model reads it. Images are never sent on: every model is treated as one that cannot see them.
fn content(result: &Value, computer_use: bool) -> Result<Outcome, String> {
    let invalid = || "MCP tool returned an invalid result; execution outcome may be uncertain";
    let items = result["content"].as_array().ok_or_else(invalid)?;
    let error = match result.get("isError") {
        None => false,
        Some(Value::Bool(error)) => *error,
        Some(_) => return Err(invalid().into()),
    };
    let mut parts = Vec::new();
    let (mut images, mut unsupported) = (0, 0);
    for item in items {
        let bad = || "MCP tool returned invalid content; execution outcome may be uncertain";
        match (
            item["type"].as_str().ok_or_else(bad)?,
            item["text"].as_str(),
        ) {
            ("text", Some(text)) => parts.push(text.to_owned()),
            ("text", None) => return Err(bad().into()),
            ("image", _) if computer_use => images += 1,
            _ => unsupported += 1,
        }
    }
    if let Some(structured) = result.get("structuredContent") {
        parts.push(structured.to_string());
    }
    if unsupported > 0 {
        parts.insert(0, format!("[{unsupported} unsupported MCP content item(s) omitted. The operation may have taken effect, but its full result cannot be represented; inspect its state before retrying.]"));
    }
    let mut body = parts.join("\n");
    if body.is_empty() {
        body = if images > 0 {
            "Screenshot captured.".into()
        } else {
            "(empty result)".into()
        };
    }
    let mut text = bounded(body);
    if images > 0 {
        text = format!("{text}\n{SCREENSHOT_NOTE}");
    }
    Ok(Outcome {
        ok: !error && unsupported == 0,
        text,
    })
}
