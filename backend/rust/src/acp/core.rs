//! One ACP turn as a state machine over the messages the agent prints: it does no input or output of its own.

use super::permission::{self, Card};
use super::preview::{command_summary, redact_text, tool_detail_preview};
use super::run::Machine;
use super::spec::{Launch, McpFile, Session, Spec, Step};
use super::text::{slice_utf16, trim};
use super::{Decision, Respond, Turn};
use crate::engine::claude_invocation::Entries;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::LazyLock,
};

const INITIALIZE_MS: u64 = 300_000;
const LOAD_MS: u64 = 120_000;
const NEW_MS: u64 = 300_000;
const REQUEST_MS: u64 = 120_000;
const ASK_MS: u64 = 15 * 60_000;
const CANCEL_MS: u64 = 5_000;
const COMPLETION_MS: u64 = 2_000;
const MAX_CALLS: usize = 256;
const ERROR_MAX: usize = 1_500;

const NOBODY_ANSWERED: &str = "OpenMausBot: nobody answered this permission request in time. Skip this action and finish what you can without it.";

pub(super) enum Out {
    Send(Value),
    Event(Value),
    Finished,
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Initialize,
    Authenticate,
    Resume,
    New,
    Configure,
    Prompt,
    Done,
}

impl Phase {
    fn method(self) -> &'static str {
        match self {
            Self::Initialize => "initialize",
            Self::Authenticate => "authenticate",
            Self::Resume => "session/load",
            Self::New => "session/new",
            Self::Configure => "session/set_config_option",
            Self::Prompt | Self::Done => "session/prompt",
        }
    }
}

struct Ask {
    id: String,
    rpc: Value,
    card: Card,
    deadline: u64,
}

pub(super) struct Setup {
    pub turn: Turn,
    pub env: Entries<String>,
    pub home: std::path::PathBuf,
    pub cwd: String,
    pub mcp: Vec<Value>,
    pub saved_model: Option<String>,
    pub version: String,
    /// How long a silent prompt with no tool running lasts; 0 waits for ever.
    pub idle_ms: u64,
}

pub(super) struct Core {
    spec: &'static Spec,
    setup: Setup,
    phase: Phase,
    next_id: u64,
    pending: u64,
    deadline: Option<u64>,
    now: u64,
    init: Value,
    session_id: Option<String>,
    result: Value,
    steps: VecDeque<Step>,
    step: Option<Step>,
    asked_mode: Option<String>,
    rebuilt: bool,
    replayed: bool,
    completion: Option<Value>,
    prompt_sent: bool,
    stopped: bool,
    asks: Vec<Ask>,
    asked: u64,
    text: String,
    calls: HashMap<String, Map<String, Value>>,
    shown: HashMap<String, Map<String, Value>>,
    running: HashSet<String>,
    ended: HashSet<String>,
    hidden: HashSet<String>,
    unkeyed: VecDeque<String>,
    unkeyed_count: u64,
    produced: bool,
    replied: bool,
    thought_after_reply: bool,
    out: Vec<Out>,
}

/// Leaked harness messages some agents echo into their reply.
fn strip_harness(text: &str) -> String {
    static PATTERNS: LazyLock<[Regex; 4]> = LazyLock::new(|| {
        [
            r"(?i)(?:(?:The following is a|Notice: This is a)\s*<SYSTEM_(?:MESSAGE|NOTIFICATION)>[^\n]*\n*)?<SYSTEM_(?:MESSAGE|NOTIFICATION)>[\s\S]*?</SYSTEM_(?:MESSAGE|NOTIFICATION)>",
            r"(?i)(?:(?:The following is a|Notice: This is a)\s*<SYSTEM_(?:MESSAGE|NOTIFICATION)>[^\n]*\n*)?<SYSTEM_(?:MESSAGE|NOTIFICATION)>[\s\S]*$",
            r"(?im)^(?:The following is a|Notice: This is a)\s*<SYSTEM_(?:MESSAGE|NOTIFICATION)>[^\n]*\n?",
            r"(?i)</?SYSTEM_(?:MESSAGE|NOTIFICATION)>",
        ]
        .map(|pattern| Regex::new(pattern).expect("fixed pattern"))
    });
    let mut text = text.to_owned();
    for pattern in PATTERNS.iter() {
        text = pattern.replace_all(&text, "").into_owned();
    }
    trim(&text).to_owned()
}

fn ends_on_tool_markup(text: &str) -> bool {
    let text = text.trim_end();
    ["</parameter>", "</invoke>", "<tool_call>"]
        .iter()
        .any(|tail| text.ends_with(tail))
        || text
            .rfind("<parameter")
            .is_some_and(|open| !text[open..].contains("</parameter>"))
}

fn rpc_words(error: &Value, method: &str) -> String {
    let message = error["message"].as_str().unwrap_or("request failed");
    let data = &error["data"];
    let detail = data
        .as_str()
        .or_else(|| data["details"].as_str())
        .or_else(|| data["message"].as_str())
        .or_else(|| data["error"]["message"].as_str())
        .filter(|detail| !detail.is_empty() && *detail != message);
    let words = match detail {
        Some(detail) => format!("{message}: {detail} ({method})"),
        None => format!("{message} ({method})"),
    };
    slice_utf16(&redact_text(&words), ERROR_MAX)
}

fn signed_out_error(error: &Value) -> bool {
    error["code"] == -32000
        && error["message"].as_str().is_some_and(|message| {
            let message = message.to_ascii_lowercase();
            !message.contains("mcp")
                && (message.starts_with("authentication required")
                    || message.contains("log in to use devin"))
        })
}

fn stop_words(reason: &str, name: &str) -> Value {
    let (key, words) = match reason {
        "refusal" => (
            "chat.notice.stop.refusal",
            format!(
                "{name} refused to go on with this request (stop reason: {reason}). Try again, reword the request, or switch this bot to another AI."
            ),
        ),
        "max_tokens" => (
            "chat.notice.stop.maxTokens",
            format!(
                "{name}'s reply reached its maximum length before it finished (stop reason: {reason}). Ask it to continue, or ask for a shorter answer."
            ),
        ),
        "max_turn_requests" => (
            "chat.notice.stop.maxRequests",
            format!(
                "The turn made as many model requests as one turn may before it finished (stop reason: {reason}). Ask it to carry on from where it stopped, or split the task."
            ),
        ),
        _ => {
            return notice(
                "chat.notice.acpNoReason",
                name,
                "stopped without saying why.",
            );
        }
    };
    json!({"message": words, "text": {"key": key, "params": {"provider": name, "reason": reason}}})
}

fn notice(key: &str, name: &str, words: &str) -> Value {
    json!({"message": format!("{name} {words}"), "text": {"key": key, "params": {"provider": name}}})
}

fn usage(result: &Value) -> Option<Value> {
    let usage = if result["usage"].is_null() {
        &result["_meta"]
    } else {
        &result["usage"]
    };
    let (input, output) = (
        usage["inputTokens"].as_u64(),
        usage["outputTokens"].as_u64(),
    );
    if input.is_none() && output.is_none() {
        return None;
    }
    let (mut input, output) = (input.unwrap_or(0), output.unwrap_or(0));
    let cached = usage["cachedReadTokens"]
        .as_u64()
        .filter(|count| *count > 0);
    let mut event = json!({"type": "thread.token-usage.updated", "output": output});
    if let Some(cached) = cached {
        let beside = usage["totalTokens"]
            .as_u64()
            .is_none_or(|total| total >= input.saturating_add(output).saturating_add(cached));
        let shown = if beside { cached } else { cached.min(input) };
        if beside {
            input = input.saturating_add(cached);
        }
        event["cachedInput"] = json!(shown);
    }
    event["input"] = json!(input);
    Some(event)
}

fn one_line_title(value: &str) -> String {
    static BREAKS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\s*[\r\n]+\s*").expect("fixed pattern"));
    let flat = BREAKS.replace_all(value, " ");
    slice_utf16(trim(&redact_text(&flat)), 80)
}

fn tool_fields(call: &Map<String, Value>) -> Map<String, Value> {
    let input = call.get("rawInput");
    let summary = input
        .and_then(|input| {
            input["command"]
                .as_str()
                .or_else(|| input["CommandLine"].as_str())
        })
        .map(command_summary)
        .filter(|summary| !summary.is_empty());
    let title = match &summary {
        Some(summary) => slice_utf16(summary, 80),
        None => call
            .get("title")
            .and_then(Value::as_str)
            .map(one_line_title)
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| "tool".to_owned()),
    };
    let location = call
        .get("locations")
        .into_iter()
        .chain(call.get("content"))
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|part| part["path"].as_str())
        .find(|path| !trim(path).is_empty());
    let targeted = input.is_some_and(|input| {
        [
            "path",
            "file_path",
            "filePath",
            "target_file",
            "file",
            "uri",
            "filename",
            "notebook_path",
        ]
        .iter()
        .any(|key| {
            input[*key]
                .as_str()
                .is_some_and(|value| !trim(value).is_empty())
        })
    });
    let source = match (location, targeted, input) {
        (Some(path), false, Some(Value::Object(object))) => {
            let mut object = object.clone();
            object.insert("path".into(), json!(path));
            Some(Value::Object(object))
        }
        (Some(path), false, None) => Some(json!({"path": path})),
        _ => input.cloned(),
    };
    let preview = tool_detail_preview(source.as_ref())
        .or_else(|| location.and_then(|path| tool_detail_preview(Some(&json!({"path": path})))));
    let mut fields = Map::new();
    fields.insert("title".into(), json!(title));
    if let Some(summary) = summary {
        fields.insert("summary".into(), json!(summary));
    }
    if let Some(preview) = preview {
        fields.insert("input".into(), json!(preview));
    }
    fields
}

fn cancelled() -> Value {
    json!({"outcome": {"outcome": "cancelled"}})
}

fn selected(option: &str) -> Value {
    json!({"outcome": {"outcome": "selected", "optionId": option}})
}

fn reply(id: &Value, result: Value) -> Out {
    Out::Send(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

impl Core {
    pub fn new(spec: &'static Spec, setup: Setup) -> Self {
        Self {
            spec,
            setup,
            phase: Phase::Initialize,
            next_id: 1,
            pending: 0,
            deadline: None,
            now: 0,
            init: Value::Null,
            session_id: None,
            result: Value::Null,
            steps: VecDeque::new(),
            step: None,
            asked_mode: None,
            rebuilt: false,
            replayed: false,
            completion: None,
            prompt_sent: false,
            stopped: false,
            asks: Vec::new(),
            asked: 0,
            text: String::new(),
            calls: HashMap::new(),
            shown: HashMap::new(),
            running: HashSet::new(),
            ended: HashSet::new(),
            hidden: HashSet::new(),
            unkeyed: VecDeque::new(),
            unkeyed_count: 0,
            produced: false,
            replied: false,
            thought_after_reply: false,
            out: Vec::new(),
        }
    }

    fn emit(&mut self, event: Value) {
        self.out.push(Out::Event(event));
    }

    fn request(&mut self, phase: Phase, method: &str, params: Value, within: u64) {
        self.phase = phase;
        self.pending = self.next_id;
        self.next_id += 1;
        self.deadline = (within > 0).then(|| self.now.saturating_add(within));
        self.out.push(Out::Send(
            json!({"jsonrpc": "2.0", "id": self.pending, "method": method, "params": params}),
        ));
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.out.push(Out::Send(
            json!({"jsonrpc": "2.0", "method": method, "params": params}),
        ));
    }

    /// Every message puts the silence guard off; a running tool or an open card holds it.
    fn arm_prompt(&mut self) {
        if self.phase == Phase::Prompt && !self.stopped && self.completion.is_none() {
            let held = !self.running.is_empty() || !self.asks.is_empty();
            self.deadline = (self.setup.idle_ms > 0 && !held)
                .then(|| self.now.saturating_add(self.setup.idle_ms));
        }
    }

    fn answered(&mut self, result: &Value) {
        match self.phase {
            Phase::Initialize => {
                self.init = result.clone();
                let accepts = result["agentCapabilities"]["promptCapabilities"]["image"] == true
                    || (self.spec.kind == "grokAgent" && grok_takes_images_unsaid(result));
                // Grok goes on without an earlier message's picture, never without this one's.
                let only_replayed = self.spec.kind == "grokAgent"
                    && self.setup.turn.images.len() == self.setup.turn.replayed_images;
                if !accepts && only_replayed {
                    self.setup.turn.images.clear();
                }
                if self.spec.images && !accepts && !self.setup.turn.images.is_empty() {
                    let message = format!(
                        "{} is configured for image attachments, but this installed runtime does not advertise ACP image input. Update the {} CLI or send the message without an image.",
                        self.spec.name, self.spec.name
                    );
                    return self.fail(json!({"message": message}), "rpc_error", false);
                }
                let offered: Vec<&str> = result["authMethods"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|method| method["id"].as_str())
                    .collect();
                match (self.spec.auth)(&offered, &self.setup.env, &self.setup.home) {
                    Some(method) => {
                        let mut params = json!({"methodId": method});
                        if let Some(meta) = (self.spec.auth_meta)(&self.setup.env) {
                            params["_meta"] = meta;
                        }
                        self.request(Phase::Authenticate, "authenticate", params, INITIALIZE_MS);
                    }
                    None => match self.spec.auth_required {
                        Some(note) => self.fail(json!({"message": note}), "auth_required", true),
                        None => self.open_session(),
                    },
                }
            }
            Phase::Authenticate => self.open_session(),
            Phase::Resume => {
                self.session_id = self.setup.turn.resume_cursor.clone();
                self.result = result.clone();
                self.configure();
            }
            Phase::New => {
                let Some(id) = result["sessionId"].as_str().filter(|id| !id.is_empty()) else {
                    let message = "session/new returned no sessionId";
                    return self.fail(json!({"message": message}), "rpc_error", false);
                };
                self.session_id = Some(id.to_owned());
                self.result = result.clone();
                self.configure();
            }
            Phase::Configure => {
                if let Some(options) = result["configOptions"].as_array() {
                    self.result["configOptions"] = json!(options);
                }
                if let Some(Step {
                    confirm: Some((id, value)),
                    refused,
                    ..
                }) = self.step.take()
                {
                    let confirmed = result["configOptions"].as_array().is_some_and(|options| {
                        options
                            .iter()
                            .any(|option| option["id"] == id && option["currentValue"] == *value)
                    });
                    if !confirmed {
                        return self.fail_after_session(refused);
                    }
                }
                self.next_step();
            }
            Phase::Prompt => self.finish_prompt(result),
            Phase::Done => {}
        }
    }

    fn refused(&mut self, error: &Value) {
        let phase = self.phase;
        match phase {
            Phase::Authenticate if self.spec.auth_required.is_none() => self.open_session(),
            Phase::Resume if !signed_out_error(error) => self.rebuild(),
            Phase::Configure => {
                let Some(step) = self.step.take() else {
                    return;
                };
                if error["code"]
                    .as_i64()
                    .is_some_and(|code| step.ignore.contains(&code))
                {
                    return self.next_step();
                }
                let why = redact_text(error["message"].as_str().unwrap_or("request failed"));
                self.fail_after_session(format!("{}: {why}{}", step.refused, step.hint));
            }
            _ => {
                let message = rpc_words(error, phase.method());
                let auth = signed_out_error(error);
                let reason = if auth { "auth_required" } else { "rpc_error" };
                self.fail(json!({"message": message}), reason, auth);
            }
        }
    }

    fn mcp(&self) -> Vec<Value> {
        if self.spec.mcp_file == McpFile::Flag {
            Vec::new()
        } else {
            self.setup.mcp.clone()
        }
    }

    fn open_session(&mut self) {
        match self.setup.turn.resume_cursor.clone() {
            Some(cursor) => {
                let params =
                    json!({"sessionId": cursor, "cwd": self.setup.cwd, "mcpServers": self.mcp()});
                self.request(Phase::Resume, "session/load", params, LOAD_MS);
            }
            None => self.new_session(),
        }
    }

    fn new_session(&mut self) {
        let params = json!({"cwd": self.setup.cwd, "mcpServers": self.mcp()});
        self.request(Phase::New, "session/new", params, NEW_MS);
    }

    fn rebuild(&mut self) {
        if self.setup.turn.recovery_text.is_none() {
            let message = format!(
                "{} session could not be resumed and the turn carries no recovery text to rebuild from",
                self.spec.name
            );
            return self.fail(json!({"message": message}), "rpc_error", false);
        }
        self.rebuilt = true;
        self.new_session();
    }

    fn configure(&mut self) {
        let Some(id) = self.session_id.clone() else {
            return;
        };
        let steps = (self.spec.steps)(
            &Launch {
                turn: &self.setup.turn,
                env: &self.setup.env,
                saved_model: self.setup.saved_model.as_deref(),
            },
            &Session {
                id: &id,
                result: &self.result,
            },
        );
        match steps {
            Ok(steps) => {
                self.asked_mode = steps
                    .iter()
                    .find(|step| step.method == "session/set_mode")
                    .and_then(|step| step.params["modeId"].as_str())
                    .or_else(|| self.result["modes"]["currentModeId"].as_str())
                    .map(str::to_owned);
                self.steps = steps.into();
                self.next_step();
            }
            Err(message) => self.fail_after_session(message),
        }
    }

    fn next_step(&mut self) {
        match self.steps.pop_front() {
            Some(step) => {
                let (method, params) = (step.method, step.params.clone());
                self.step = Some(step);
                self.request(Phase::Configure, method, params, REQUEST_MS);
            }
            None => self.prompt(),
        }
    }

    fn session_started(&mut self) {
        let model = self
            .setup
            .turn
            .model
            .clone()
            .map(Value::from)
            .or_else(|| {
                let current = &self.init["_meta"]["modelState"]["currentModelId"];
                current.is_string().then(|| current.clone())
            })
            .unwrap_or(Value::Null);
        let mut event =
            json!({"type": "session.started", "sessionId": self.session_id, "model": model});
        if self.rebuilt {
            event["rebuilt"] = json!(true);
        }
        self.emit(event);
    }

    fn fail_after_session(&mut self, message: String) {
        self.session_started();
        self.fail(json!({"message": message}), "rpc_error", false);
    }

    fn prompt(&mut self) {
        self.session_started();
        let mut turn = self.setup.turn.clone();
        if self.rebuilt
            && let Some(recovery) = turn.recovery_text.as_deref().map(trim)
            && !recovery.is_empty()
        {
            turn.text = recovery.to_owned();
        } else if !self.rebuilt
            && turn.resume_cursor.is_some()
            && let Some(resumed) = turn.resumed_prompt.take()
        {
            turn.text = resumed;
            turn.system = None;
        }
        let mut blocks = vec![json!({"type": "text", "text": (self.spec.prompt)(&turn)})];
        if self.spec.images {
            blocks.append(&mut turn.images);
        }
        if let Some(note) = self.spec.prompt_note {
            blocks.push(json!({"type": "text", "text": note}));
        }
        let params = json!({"sessionId": self.session_id, "prompt": blocks});
        self.prompt_sent = true;
        self.request(Phase::Prompt, "session/prompt", params, self.setup.idle_ms);
    }

    fn notification(&mut self, method: &str, params: &Value) {
        let ours = params["sessionId"].as_str().is_none_or(|id| {
            self.session_id
                .as_deref()
                .or(self.setup.turn.resume_cursor.as_deref())
                == Some(id)
        });
        if !ours {
            return;
        }
        if method.ends_with("x.ai/session/prompt_complete") {
            if self.phase == Phase::Prompt
                && self.spec.load_quiet_ms.is_some()
                && params["sessionId"].is_string()
            {
                self.completion = Some(params.clone());
                self.deadline = Some(self.now.saturating_add(COMPLETION_MS));
            }
            return;
        }
        if method != "session/update" {
            return;
        }
        if self.phase == Phase::Resume {
            if let Some(quiet) = self.spec.load_quiet_ms {
                self.replayed = true;
                self.deadline = Some(self.now.saturating_add(quiet));
            }
            return;
        }
        let update = &params["update"];
        if !self.prompt_sent {
            if self.spec.guard_mode
                && update["sessionUpdate"] == "current_mode_update"
                && self.asked_mode.is_some()
                && update["currentModeId"].as_str() != self.asked_mode.as_deref()
            {
                let message = format!("{} changed mode before the prompt", self.spec.name);
                self.fail_after_session(message);
            }
            return;
        }
        if params["_meta"]["isReplay"] != true && update["_meta"]["isReplay"] != true {
            self.update(update);
        }
    }

    /// Whether `update` belongs to a tool the person never sees.
    fn hides(&mut self, update: &Value) -> bool {
        let Some(hidden) = self.spec.hidden_tool else {
            return false;
        };
        let id = update["toolCallId"].as_str().unwrap_or_default();
        let finished = matches!(update["status"].as_str(), Some("completed" | "failed"));
        let named = update["_meta"]["kiro"]["toolId"] == hidden;
        if !named && !self.hidden.contains(id) {
            return false;
        }
        if finished {
            self.hidden.remove(id);
        } else if !id.is_empty() {
            self.hidden.insert(id.to_owned());
        }
        true
    }

    fn record(&mut self, update: &Value, fresh: bool) -> Map<String, Value> {
        let id = update["toolCallId"].as_str().filter(|id| !id.is_empty());
        let mut known = match id {
            Some(id) if !fresh => self.calls.get(id).cloned().unwrap_or_default(),
            _ => Map::new(),
        };
        for field in ["title", "kind", "rawInput", "locations", "content"] {
            if !update[field].is_null() {
                known.insert(field.to_owned(), update[field].clone());
            }
        }
        if let Some(id) = id {
            if self.calls.len() >= MAX_CALLS && !self.calls.contains_key(id) {
                self.calls.clear();
            }
            self.calls.insert(id.to_owned(), known.clone());
        }
        known
    }

    fn flush(&mut self) {
        let text = strip_harness(&std::mem::take(&mut self.text));
        if !text.is_empty() {
            self.emit(
                json!({"type": "item.completed", "itemType": "assistant_text", "text": text}),
            );
        }
    }

    fn track(&mut self, update: &Value, fallback: Option<&str>) {
        let Some(id) = update["toolCallId"].as_str().filter(|id| !id.is_empty()) else {
            return;
        };
        match update["status"].as_str().or(fallback) {
            Some("completed" | "failed") => {
                self.running.remove(id);
            }
            Some("pending" | "in_progress") if self.running.len() < MAX_CALLS => {
                self.running.insert(id.to_owned());
            }
            _ => {}
        }
    }

    fn end_tool(&mut self, update: &Value, id: Option<String>) {
        if let Some(id) = &id
            && !self.ended.insert(id.clone())
        {
            return;
        }
        let output = if update["rawOutput"].is_null() {
            &update["content"]
        } else {
            &update["rawOutput"]
        };
        let mut event = json!({"type": "item.completed", "itemType": "tool", "ok": update["status"] != "failed"});
        if let Some(id) = id {
            event["itemId"] = json!(id);
        }
        if let Some(output) = tool_detail_preview((!output.is_null()).then_some(output)) {
            event["output"] = json!(output);
        }
        self.produced = true;
        self.thought_after_reply = false;
        self.emit(event);
    }

    fn update(&mut self, update: &Value) {
        if self.hides(update) {
            return;
        }
        let id = update["toolCallId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        let finished = matches!(update["status"].as_str(), Some("completed" | "failed"));
        match update["sessionUpdate"].as_str().unwrap_or_default() {
            "agent_message_chunk" => {
                let content = &update["content"];
                if content["type"] == "image"
                    && let Some(data) = content["data"].as_str().filter(|data| !data.is_empty())
                {
                    self.flush();
                    self.produced = true;
                    self.emit(json!({"type": "item.completed", "itemType": "assistant_image", "data": data, "alt": "Generated image"}));
                } else if let Some(delta) = content["text"].as_str().filter(|d| !d.is_empty()) {
                    self.text.push_str(delta);
                    if !trim(delta).is_empty() {
                        self.produced = true;
                        self.replied = true;
                        self.thought_after_reply = false;
                    }
                    let start = self.text.trim_start();
                    if !start.starts_with("<SYSTEM_MESSAGE")
                        && !start.starts_with("The following is a <SYSTEM_MESSAGE")
                        && !start.starts_with("<SYSTEM_NOTIFICATION")
                    {
                        self.emit(json!({"type": "content.delta", "streamKind": "assistant_text", "delta": delta}));
                    }
                }
            }
            "agent_thought_chunk" => {
                if let Some(delta) = update["content"]["text"].as_str().filter(|d| !d.is_empty()) {
                    if self.replied && !self.ended.is_empty() {
                        self.thought_after_reply = true;
                    }
                    self.emit(json!({"type": "content.delta", "streamKind": "reasoning_text", "delta": delta}));
                }
            }
            "tool_call" => {
                self.flush();
                self.track(update, Some("pending"));
                let call = self.record(update, true);
                let item = match &id {
                    Some(id) => id.clone(),
                    None => {
                        self.unkeyed_count += 1;
                        let item = format!("acp-tool-unkeyed-{}", self.unkeyed_count);
                        if !finished && self.unkeyed.len() < MAX_CALLS {
                            self.unkeyed.push_back(item.clone());
                        }
                        item
                    }
                };
                let fields = tool_fields(&call);
                if self.shown.len() >= MAX_CALLS {
                    self.shown.clear();
                }
                self.shown.insert(item.clone(), fields.clone());
                let mut event = json!({"type": "item.started", "itemType": "tool", "itemId": item});
                if let Some(event) = event.as_object_mut() {
                    event.extend(fields);
                }
                self.emit(event);
                if finished {
                    self.end_tool(update, Some(item));
                }
            }
            "tool_call_update" => {
                self.track(update, None);
                let call = self.record(update, false);
                if let Some(id) = &id
                    && !self.ended.contains(id)
                    && let Some(previous) = self.shown.get(id).cloned()
                {
                    let mut next = tool_fields(&call);
                    let had_summary = previous.contains_key("summary");
                    for key in ["summary", "input"] {
                        if !next.contains_key(key)
                            && let Some(value) = previous.get(key)
                        {
                            next.insert(key.to_owned(), value.clone());
                        }
                    }
                    let fresh = call
                        .get("rawInput")
                        .is_some_and(|input| input["command"].is_string());
                    if !fresh
                        && (had_summary || next.get("title") == Some(&json!("tool")))
                        && let Some(title) = previous.get("title")
                    {
                        next.insert("title".into(), title.clone());
                    }
                    if next != previous {
                        self.shown.insert(id.clone(), next.clone());
                        let mut event =
                            json!({"type": "item.updated", "itemType": "tool", "itemId": id});
                        if let Some(event) = event.as_object_mut() {
                            event.extend(next);
                        }
                        self.emit(event);
                    }
                }
                if finished {
                    let id = id.clone().or_else(|| self.unkeyed.pop_front());
                    self.end_tool(update, id);
                }
            }
            "usage_update" => {
                let used = update["used"]
                    .as_u64()
                    .or_else(|| update["usage"]["used"].as_u64());
                if let Some(used) = used.filter(|used| *used > 0) {
                    let mut event = json!({"type": "thread.token-usage.updated", "input": 0, "output": 0, "contextTokens": used});
                    let size = update["size"]
                        .as_u64()
                        .or_else(|| update["usage"]["size"].as_u64());
                    if let Some(size) = size.filter(|size| *size > 0) {
                        event["contextWindow"] = json!(size);
                    }
                    self.emit(event);
                }
            }
            _ => {}
        }
        if !finished
            && matches!(
                update["sessionUpdate"].as_str(),
                Some("tool_call" | "tool_call_update")
            )
            && let Some(id) = id
        {
            let text: Vec<&str> = update["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|part| part["type"] == "content" && part["content"]["type"] == "text")
                .filter_map(|part| part["content"]["text"].as_str())
                .collect();
            let text = text.join("\n");
            if !text.is_empty() {
                self.emit(json!({"type": "item.output", "itemType": "tool", "itemId": id, "text": text, "whole": true}));
            }
        }
    }

    /// Security: the only request answered without the person is one that is refused.
    fn server_request(&mut self, id: &Value, method: &str, params: &Value) {
        if matches!(method, "fs/read_text_file" | "fs/write_text_file") {
            self.out.push(Out::Send(json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": -32602, "message": "Client file access is disabled."}})));
            return;
        }
        if method != "session/request_permission" {
            self.out.push(Out::Send(json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": -32601, "message": "method not found"}})));
            return;
        }
        let ours = self.phase == Phase::Prompt
            && !self.stopped
            && params["sessionId"]
                .as_str()
                .is_none_or(|session| self.session_id.as_deref() == Some(session));
        if !ours {
            self.out.push(reply(id, cancelled()));
            return;
        }
        let params = (self.spec.permission)(params.clone());
        self.flush();
        let call = &params["toolCall"];
        let mut shown = call["toolCallId"]
            .as_str()
            .and_then(|call| self.calls.get(call).cloned())
            .unwrap_or_default();
        for field in ["title", "kind", "rawInput", "locations", "content"] {
            if !call[field].is_null() {
                shown.insert(field.to_owned(), call[field].clone());
            }
        }
        let card = permission::card(&params, &Value::Object(shown), &self.setup.cwd);
        let usable = if card.question {
            !card.choices.is_empty()
        } else {
            card.allow.is_some()
        };
        if !usable || self.asks.len() >= MAX_CALLS {
            self.out.push(reply(id, cancelled()));
            self.emit(json!({"type": "runtime.error", "message": format!(
                "{} offered no \"allow\" permission option — cancelling the request instead of guessing",
                self.spec.name
            )}));
            self.interrupt(self.now);
            return;
        }
        self.asked += 1;
        let request_id = format!("acp-{}-{}", self.setup.turn.thread_id, self.asked);
        let mut event = json!({"type": "request.opened", "requestId": request_id});
        if let Some(event) = event.as_object_mut() {
            event.extend(card.event.clone());
        }
        self.asks.push(Ask {
            id: request_id,
            rpc: id.clone(),
            card,
            deadline: self.now.saturating_add(ASK_MS),
        });
        self.emit(event);
    }

    fn resolved(&mut self, id: &str, behavior: &str, source: &str) {
        self.emit(json!({"type": "request.resolved", "requestId": id, "behavior": behavior, "source": source}));
    }

    fn close_asks(&mut self) {
        for ask in std::mem::take(&mut self.asks) {
            self.out.push(reply(&ask.rpc, cancelled()));
            self.resolved(&ask.id, "deny", "system");
        }
    }

    fn fail(&mut self, error: Value, reason: &str, setup: bool) {
        if self.stopped {
            return self.settle(true, Some("cancelled"), None);
        }
        let mut error = error;
        if setup {
            error["setup"] = json!(true);
        }
        self.settle(false, Some(reason), Some(error));
    }

    fn finish_prompt(&mut self, result: &Value) {
        if let Some(event) = usage(result) {
            self.emit(event);
        }
        match result["stopReason"].as_str() {
            Some("end_turn") => self.settle(true, None, None),
            reason if reason == Some("cancelled") || self.stopped => {
                self.settle(true, Some("cancelled"), None);
            }
            reason => {
                let said = result["error"]
                    .as_str()
                    .or_else(|| result["message"].as_str())
                    .filter(|words| !words.is_empty());
                let error = match said {
                    Some(words) => json!({"message": slice_utf16(&redact_text(words), ERROR_MAX)}),
                    None => stop_words(reason.unwrap_or_default(), self.spec.name),
                };
                self.settle(false, Some(reason.unwrap_or("failed")), Some(error));
            }
        }
    }

    fn settle(&mut self, ok: bool, reason: Option<&str>, error: Option<Value>) {
        if self.finished() {
            return;
        }
        self.close_asks();
        let (mut ok, mut reason, mut error) = (ok, reason.map(str::to_owned), error);
        let ended = ok && !self.stopped && self.prompt_sent;
        let name = self.spec.name;
        let fragment = ended
            && self.running.is_empty()
            && self.ended.is_empty()
            && ends_on_tool_markup(&self.text);
        let thought = self.thought_after_reply;
        self.flush();
        if ended {
            let failed = if fragment {
                Some((
                    "tool_call_fragment",
                    json!({
                        "message": format!("{name}'s reply ended on a tool call it never ran, so the turn was not completed."),
                        "text": {"key": "chat.notice.acpToolCallFragment", "params": {"provider": name}},
                    }),
                ))
            } else if !self.produced {
                Some((
                    "empty_turn",
                    notice("chat.notice.acpEmpty", name, "finished without replying."),
                ))
            } else if thought {
                Some((
                    "ended_after_tools",
                    notice(
                        "chat.notice.acpEndedAfterTools",
                        name,
                        "thought right past the last tool, then finished the turn without a last reply. Ask it to continue or summarize what it did.",
                    ),
                ))
            } else {
                None
            };
            if let Some((why, words)) = failed {
                (ok, reason, error) = (false, Some(why.to_owned()), Some(words));
            }
        }
        let unsent = !ok && !self.prompt_sent;
        if let Some(mut error) = error {
            error["type"] = json!("runtime.error");
            if unsent {
                error["unsent"] = json!(true);
            }
            self.emit(error);
        }
        let mut done =
            json!({"type": "turn.completed", "ok": ok, "stopReason": reason, "cost": null});
        if unsent {
            done["unsent"] = json!(true);
        }
        self.emit(done);
        self.phase = Phase::Done;
        self.deadline = None;
        self.out.push(Out::Finished);
    }
}

impl Machine for Core {
    fn take(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.out)
    }

    fn finished(&self) -> bool {
        self.phase == Phase::Done
    }

    /// The time at which `tick` has something to do.
    fn next_deadline(&self) -> Option<u64> {
        if self.finished() {
            return None;
        }
        self.asks
            .iter()
            .map(|ask| ask.deadline)
            .chain(self.deadline)
            .min()
    }

    fn start(&mut self, now: u64) {
        self.now = now;
        self.emit(json!({"type": "turn.started"}));
        let mut capabilities = json!({
            "fs": {"readTextFile": false, "writeTextFile": false},
            "terminal": false,
        });
        if let Some(meta) = self.spec.capabilities_meta {
            capabilities["_meta"] = meta();
        }
        let mut params = json!({
            "protocolVersion": 1,
            "clientInfo": {"name": "openmausbot", "version": self.setup.version},
            "clientCapabilities": capabilities,
        });
        if let Some(meta) = self.spec.initialize_meta {
            params["_meta"] = meta();
        }
        self.request(Phase::Initialize, "initialize", params, INITIALIZE_MS);
    }

    fn message(&mut self, message: Value, now: u64) {
        self.now = now;
        if self.finished() || !message.is_object() {
            return;
        }
        let id = message.get("id").filter(|id| !id.is_null());
        match message.get("method").and_then(Value::as_str) {
            Some(method) => match id {
                Some(id) => {
                    let id = id.clone();
                    self.server_request(&id, method, &message["params"]);
                }
                None => self.notification(method, &message["params"]),
            },
            None if self.pending != 0 && id.and_then(Value::as_u64) == Some(self.pending) => {
                self.pending = 0;
                match message.get("error").filter(|error| !error.is_null()) {
                    Some(error) => self.refused(error),
                    None => self.answered(&message["result"]),
                }
            }
            None => {}
        }
        self.arm_prompt();
    }

    fn respond(
        &mut self,
        request_id: &str,
        decision: Decision,
        text: Option<&str>,
        now: u64,
    ) -> Respond {
        self.now = now;
        let Some(index) = self.asks.iter().position(|ask| ask.id == request_id) else {
            return Respond::Unavailable;
        };
        if self.finished() {
            return Respond::Unavailable;
        }
        let ask = self.asks.remove(index);
        let (outcome, behavior, answered) = match decision {
            Decision::Answer if ask.card.question => {
                let answer = trim(text.unwrap_or_default());
                match ask.card.choices.iter().find(|(name, _)| name == answer) {
                    Some((_, option)) => (selected(option), "answer", Respond::Answered),
                    None => {
                        self.out.push(reply(&ask.rpc, cancelled()));
                        self.resolved(&ask.id, "deny", "user");
                        self.emit(json!({"type": "runtime.error", "message": "That answer isn't one of the choices this AI can take, so the question was closed and the turn stopped. Ask again and pick one of the options."}));
                        self.interrupt(now);
                        return Respond::Rejected;
                    }
                }
            }
            Decision::Allow if !ask.card.question => match &ask.card.allow {
                Some(option) => (selected(option), "allow", Respond::AllowedOnce),
                None => (cancelled(), "deny", Respond::Unavailable),
            },
            _ => (
                ask.card.reject.as_deref().map_or_else(cancelled, selected),
                "deny",
                Respond::Rejected,
            ),
        };
        self.out.push(reply(&ask.rpc, outcome));
        self.resolved(&ask.id, behavior, "user");
        self.arm_prompt();
        answered
    }

    fn interrupt(&mut self, now: u64) {
        self.now = now;
        if self.finished() || self.stopped {
            return;
        }
        self.stopped = true;
        self.close_asks();
        if self.prompt_sent {
            let mut params = json!({"sessionId": self.session_id});
            if let Some(meta) = self.spec.cancel_meta {
                params["_meta"] = meta();
            }
            self.notify("session/cancel", params);
            self.deadline = Some(now.saturating_add(CANCEL_MS));
        } else {
            self.settle(true, Some("cancelled"), None);
        }
    }

    fn tick(&mut self, now: u64) {
        self.now = now;
        while let Some(index) = self.asks.iter().position(|ask| ask.deadline <= now) {
            let ask = self.asks.remove(index);
            self.emit(json!({"type": "runtime.error", "message": NOBODY_ANSWERED}));
            let outcome = ask.card.reject.as_deref().map_or_else(cancelled, selected);
            self.out.push(reply(&ask.rpc, outcome));
            self.resolved(&ask.id, "deny", "timeout");
            self.arm_prompt();
        }
        if self.finished() || self.deadline.is_none_or(|deadline| deadline > now) {
            return;
        }
        self.deadline = None;
        if self.stopped {
            return self.settle(true, Some("cancelled"), None);
        }
        match self.phase {
            Phase::Prompt => match self.completion.take() {
                Some(result) => self.finish_prompt(&result),
                None => {
                    let ms = self.setup.idle_ms;
                    let limit = if ms >= 120_000 && ms % 60_000 == 0 {
                        format!("{} min", ms / 60_000)
                    } else {
                        format!("{} s", (ms + 500) / 1000)
                    };
                    let message = format!(
                        "{} sent nothing for {limit} with no tool running, so the turn was stopped as stuck. Send the message again to retry.",
                        self.spec.name
                    );
                    self.notify("session/cancel", json!({"sessionId": self.session_id}));
                    self.fail(json!({"message": message}), "rpc_error", false);
                }
            },
            Phase::Resume if self.replayed => {
                self.pending = 0;
                self.answered(&json!({}));
            }
            Phase::Resume => {
                self.pending = 0;
                self.rebuild();
            }
            phase => {
                let message = format!(
                    "{} did not answer {} in time",
                    self.spec.name,
                    phase.method()
                );
                self.fail(json!({"message": message}), "rpc_error", false);
            }
        }
    }

    /// The process ended before the turn did.
    fn exit(&mut self, how: &str, detail: &str) {
        if self.finished() {
            return;
        }
        if self.stopped {
            return self.settle(true, Some("cancelled"), None);
        }
        let message = format!(
            "{} exited {how} before the prompt result{detail}",
            self.spec.name
        );
        self.fail(json!({"message": message}), "exit_before_result", false);
    }
}

/// `grokAcceptsUnadvertisedImages`: Grok Build 1.0.25 and later take pictures without saying so.
fn grok_takes_images_unsaid(init: &Value) -> bool {
    init["_meta"]["grokShell"] == true
        && init["_meta"]["agentVersion"]
            .as_str()
            .and_then(|version| version.strip_prefix("1.0."))
            .filter(|patch| patch.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|patch| patch.parse::<u64>().ok())
            .is_some_and(|patch| patch >= 25)
}
