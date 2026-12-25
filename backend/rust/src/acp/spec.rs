use super::{Host, Turn};
use crate::engine::claude_invocation::Entries;
use serde_json::{Value, json};
use std::path::Path;

/// One configuration request sent between the session and the prompt.
pub(super) struct Step {
    pub method: &'static str,
    pub params: Value,
    pub ignore: &'static [i64],
    pub confirm: Option<(&'static str, String)>,
    pub refused: String,
    pub hint: &'static str,
}

impl Step {
    pub fn new(method: &'static str, params: Value, refused: impl Into<String>) -> Self {
        Self {
            method,
            params,
            ignore: &[],
            confirm: None,
            refused: refused.into(),
            hint: "",
        }
    }

    pub fn set_config(session: &str, id: &'static str, value: &str, refused: String) -> Self {
        let params = json!({"sessionId": session, "configId": id, "value": value});
        Self::new("session/set_config_option", params, refused)
    }
}

/// What the session reported, for the steps that depend on it.
pub(super) struct Session<'a> {
    pub id: &'a str,
    pub result: &'a Value,
}

pub(super) struct Launch<'a> {
    pub turn: &'a Turn,
    pub env: &'a Entries<String>,
    /// The model the engine's own settings file names.
    pub saved_model: Option<&'a str>,
}

/// An engine that takes its MCP servers from a file instead of the session.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum McpFile {
    No,
    /// Named by this environment variable.
    Env(&'static str),
    /// Named by `--additional-mcp-config @path`, and left out of the session.
    Flag,
}

pub(super) struct Spec {
    /// Node's driver kind.
    pub kind: &'static str,
    pub name: &'static str,
    pub cli: &'static str,
    /// The provider keys this engine signs in with; every other credential is removed.
    pub keep: &'static [&'static str],
    /// Whether this engine asks before it runs a command with nothing set in a file of the person's.
    pub asks: bool,
    pub args: fn(&Launch) -> Vec<String>,
    /// Adjusts the child's environment and returns the model its settings name.
    pub env: fn(&mut Entries<String>, &Host, &[String]) -> Option<String>,
    /// The turn's refusal when the engine cannot be started signed out.
    pub signed_out: fn(&Entries<String>, &Host, &[String]) -> Option<&'static str>,
    pub auth: fn(&[&str], &Entries<String>, &Path) -> Option<String>,
    pub auth_meta: fn(&Entries<String>) -> Option<Value>,
    /// The refusal when no offered sign-in method is usable.
    pub auth_required: Option<&'static str>,
    pub initialize_meta: Option<fn() -> Value>,
    pub capabilities_meta: Option<fn() -> Value>,
    pub cancel_meta: Option<fn() -> Value>,
    /// Grok can leave session/load unanswered after replaying, so a replay this long quiet counts as loaded.
    pub load_quiet_ms: Option<u64>,
    pub steps: fn(&Launch, &Session) -> Result<Vec<Step>, String>,
    pub prompt: fn(&Turn) -> String,
    /// A last text block, after the person's message.
    pub prompt_note: Option<&'static str>,
    /// The engine takes pictures in the prompt when its runtime says so, and `unadvertised_images` knows a runtime that
    /// takes them without saying it.
    pub images: bool,
    pub unadvertised_images: fn(&Value) -> bool,
    pub permission: fn(Value) -> Value,
    /// A mode the agent leaves before the prompt ends the turn.
    pub guard_mode: bool,
    pub mcp_file: McpFile,
    /// `_meta.kiro.toolId` of a tool the person never sees.
    pub hidden_tool: Option<&'static str>,
}

pub(super) fn system_then_text(turn: &Turn) -> String {
    match turn.system.as_deref() {
        Some(system) if !system.is_empty() => format!("{system}\n\n{}", turn.text),
        _ => turn.text.clone(),
    }
}

pub(super) const BASE: Spec = Spec {
    kind: "",
    name: "",
    cli: "",
    keep: &[],
    asks: true,
    args: |_| Vec::new(),
    env: |_, _, _| None,
    signed_out: |_, _, _| None,
    auth: |_, _, _| None,
    auth_meta: |_| None,
    auth_required: None,
    initialize_meta: None,
    capabilities_meta: None,
    cancel_meta: None,
    load_quiet_ms: None,
    steps: |_, _| Ok(Vec::new()),
    prompt: system_then_text,
    permission: |params| params,
    prompt_note: None,
    images: false,
    unadvertised_images: |_| false,
    guard_mode: false,
    mcp_file: McpFile::No,
    hidden_tool: None,
};

pub(super) fn words(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

/// The session's `model` option is set when the turn names another model.
pub(super) fn select_model(
    name: &str,
    launch: &Launch,
    session: &Session,
    agent_default: Option<&str>,
) -> Result<Vec<Step>, String> {
    let Some(wanted) = launch
        .turn
        .model
        .as_deref()
        .filter(|model| !model.is_empty())
    else {
        return Ok(Vec::new());
    };
    if agent_default == Some(wanted) {
        return Ok(Vec::new());
    }
    let option = session.result["configOptions"]
        .as_array()
        .and_then(|options| options.iter().find(|option| option["id"] == "model"));
    if let Some(option) = option {
        if option["currentValue"] == wanted {
            return Ok(Vec::new());
        }
        let mut step = Step::set_config(
            session.id,
            "model",
            wanted,
            format!("{name} did not switch to {wanted}"),
        );
        step.confirm = Some(("model", wanted.to_owned()));
        return Ok(vec![step]);
    }
    let models = &session.result["models"];
    if models["currentModelId"] == wanted {
        return Ok(Vec::new());
    }
    let offered = models["availableModels"]
        .as_array()
        .is_some_and(|all| all.iter().any(|model| model["modelId"] == wanted));
    if !offered {
        return Err(format!("{name} does not advertise model {wanted}"));
    }
    Ok(vec![Step::new(
        "session/set_model",
        json!({"sessionId": session.id, "modelId": wanted}),
        format!("{name} did not switch to {wanted}"),
    )])
}

/// A mode the reply must confirm before any prompt.
pub(super) fn confirmed_mode(name: &str, session: &Session, id: &'static str, value: &str) -> Step {
    let refused = format!("{name} did not switch to permission mode \"{value}\"");
    let mut step = Step::set_config(session.id, id, value, refused);
    step.confirm = Some((id, value.to_owned()));
    step
}

/// The advertised mode that asks before acting.
pub(super) fn ask_mode(result: &Value) -> Option<String> {
    let modes = result["modes"]["availableModes"].as_array()?;
    ["default", "ask", "normal"].iter().find_map(|wanted| {
        modes.iter().find_map(|mode| {
            let id = mode["id"].as_str()?;
            id.eq_ignore_ascii_case(wanted).then(|| id.to_owned())
        })
    })
}
