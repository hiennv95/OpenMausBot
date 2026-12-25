//! The state of one Codex turn, with no I/O: every line the app-server prints goes in, and what to emit and write comes out.
use super::ask::{self, Protocol};
use super::elicitation;
use super::errors::{self, Route};
use super::json::{
    Fields, count, is_blank, js_string, last_utf16, non_empty_str, number, number_or_zero, truthy,
};
use super::preview::{command_summary, plan_checklist, tool_detail_preview};
use super::text::trim;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

const PERMISSION_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const DENY_TIMEOUT_NOTE: &str = "OpenMausBot: nobody answered this permission request in time. Skip this action and finish what you can without it.";
const MAX_EARLY_NOTIFICATIONS: usize = 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SteerOutcome {
    Steered,
    Refused,
    Indeterminate,
}

impl SteerOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Steered => "steered",
            Self::Refused => "refused",
            Self::Indeterminate => "indeterminate",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Decision {
    Allow,
    Deny,
    Answer,
}

impl Decision {
    fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
            Self::Answer => "answer",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    User,
    Timeout,
    System,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Timeout => "timeout",
            Self::System => "system",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Respond {
    AllowedOnce,
    Rejected,
    Answered,
    Unavailable,
}

impl Respond {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AllowedOnce => "allowed-once",
            Self::Rejected => "rejected",
            Self::Answered => "answered",
            Self::Unavailable => "unavailable",
        }
    }
}

pub(super) enum Effect {
    Emit(Fields),
    Write(Value),
}

pub(super) enum Failure {
    Rpc { message: String, error: Value },
    Timeout { method: String, ms: u64 },
    Plain(String),
    Settled,
}

impl Failure {
    pub fn message(&self) -> String {
        match self {
            Self::Rpc { message, .. } | Self::Plain(message) => message.clone(),
            Self::Timeout { method, ms } => format!("codex {method} timed out after {ms}ms"),
            Self::Settled => "turn settled".into(),
        }
    }

    /// The value `codexInvalidEncryptedContent` reads: a thrown error with its message and, for an RPC error, its data.
    pub fn as_error_value(&self) -> Value {
        match self {
            Self::Rpc { message, error } => json!({"message": message, "data": error["data"]}),
            other => json!({"message": other.message()}),
        }
    }
}

enum Pending {
    Flow {
        method: String,
        requested_thread: Option<String>,
    },
    Steer(oneshot::Sender<SteerOutcome>),
    Interrupt,
    AsyncAnswer {
        request_id: String,
        tx: oneshot::Sender<Respond>,
    },
}

struct Waiting {
    pending: Pending,
    method: String,
    ms: u64,
    deadline: Instant,
}

enum Reply {
    Permission(PermissionReply),
    Form(elicitation::Form),
    Question(Vec<Protocol>),
    Async,
}

#[derive(Clone, Copy)]
struct PermissionReply {
    legacy: bool,
    mcp: bool,
    additional: bool,
}

struct Ask {
    request_id: String,
    rpc_id: Value,
    reply: Reply,
    permissions: Value,
    app_allow: Option<Value>,
    deadline: Option<Instant>,
}

pub(super) struct Completion {
    pub ok: bool,
    pub stop_reason: Option<String>,
}

#[derive(Clone)]
pub(super) struct Usage {
    input: f64,
    output: f64,
    cached_input: Option<f64>,
}

impl Usage {
    /// A `thread/tokenUsage/updated` total.
    pub fn total(total: &Value) -> Self {
        Self {
            input: number_or_zero(&total["inputTokens"]),
            output: number_or_zero(&total["outputTokens"]),
            cached_input: Some(number_or_zero(&total["cachedInputTokens"])),
        }
    }
}

pub(super) struct Relaunch {
    pub reason: String,
    pub message: String,
    pub failed_stop: &'static str,
    /// Replaces a kept process: no retry is told and no attempt is spent.
    pub quiet: bool,
}

impl Relaunch {
    pub fn quiet() -> Self {
        Self {
            reason: String::new(),
            message: "Codex did not shut down while being replaced".into(),
            failed_stop: "rpc_error",
            quiet: true,
        }
    }
}

/// What a turn on Codex's own ChatGPT login needs to tell a refused or half-written login from other failures.
pub(super) struct LoginWatch {
    /// The login file's stamp now, when Codex's own ChatGPT login is stored there.
    pub mark: std::sync::Arc<dyn Fn() -> Option<String> + Send + Sync>,
    /// The login file's stamp when this launch started.
    pub launched: Option<String>,
    pub attempt: u32,
    pub max_attempts: u32,
    pub race_retried: bool,
}

pub(super) enum Closed {
    Relaunch(Relaunch),
    Settled,
}

pub(super) struct Core {
    pub effects: Vec<Effect>,
    pub flow: Option<Result<Value, Failure>>,
    pub completion: Option<Completion>,
    pub codex_thread_id: Option<String>,
    pub codex_turn_id: Option<String>,
    pub settled: bool,
    pub abandoned: bool,
    pub stop_requested: bool,
    pub interrupt_requested: bool,
    pub resumed_native_thread: bool,
    pub forget_login: bool,
    pub login: Option<LoginWatch>,
    pub relaunch_request: Option<Relaunch>,
    auth_recovery: bool,
    pub startup: super::mcp::Startup,
    pub rollout: Option<super::rollout::Mark>,
    pub stderr: String,
    pub stderr_since_output: String,
    pub route: Route,
    command_cwd: Option<String>,
    next_id: i64,
    waiting: HashMap<i64, Waiting>,
    starting_native_turn: bool,
    early: Vec<Value>,
    asks: Vec<Ask>,
    usage: Option<Usage>,
    usage_baseline: Option<Usage>,
    /// The thread's running token total as this process last told it.
    usage_total: Option<Usage>,
    /// This launch took over a kept process.
    pub reused: bool,
    last_text: String,
    saw_stream_delta: bool,
    streamed: bool,
    last_error: String,
    last_error_setup: bool,
    retry_error: String,
    invalid_encrypted: bool,
    invalidated_session_id: Option<String>,
    seen_reviews: HashSet<String>,
    review_warning: bool,
    timed_out_review: bool,
    last_plan: Option<String>,
    retry_mode: String,
    steer_timeout: Duration,
    notice_plan: bool,
    pub child_exited: bool,
    pub compacted: bool,
    pub interrupt_done: bool,
    ids: Box<dyn FnMut() -> String + Send>,
}

fn event(kind: &str, extra: Value) -> Fields {
    let mut fields = Fields::new();
    fields.insert("type".into(), json!(kind));
    if let Value::Object(more) = extra {
        fields.extend(more);
    }
    fields
}

fn message_item(item: &Value) -> Fields {
    let mut fields = Fields::new();
    if let Some(id) = non_empty_str(&item["id"]) {
        fields.insert("itemId".into(), json!(id));
    }
    fields
}

fn with(mut fields: Fields, more: Fields) -> Fields {
    fields.extend(more);
    fields
}

static REVIEW_TIMEOUT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)automatic approval review.*timed out").expect("pattern"));
static MCP_TOOL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#" to run tool "([^\n\r\u{2028}\u{2029}]*)"\?$"#).expect("pattern")
});

fn command_line(command: &Value) -> Option<String> {
    match command {
        Value::String(text) => (!is_blank(text)).then(|| text.clone()),
        Value::Array(words) if !words.is_empty() && words.iter().all(Value::is_string) => Some(
            words
                .iter()
                .map(|word| {
                    let word = word.as_str().unwrap_or_default();
                    let bare = !word.is_empty()
                        && word
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
                    if bare {
                        word.to_owned()
                    } else {
                        format!("'{}'", word.replace('\'', "'\\''"))
                    }
                })
                .collect::<Vec<_>>()
                .join(" "),
        ),
        _ => None,
    }
}

fn permission_command(command: &Value, cwd: &Value) -> Option<Value> {
    let command = command
        .as_str()
        .filter(|text| !is_blank(text) && !text.contains('\0'))?;
    let cwd = cwd
        .as_str()
        .filter(|text| text.starts_with('/') && !text.contains('\0'))?;
    Some(json!({"command": command, "cwd": cwd}))
}

fn granted_permissions(raw: &Value) -> Value {
    match raw.as_object() {
        Some(map) => Value::Object(
            map.iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        ),
        None => json!({}),
    }
}

fn additional_permission_summary(permissions: &Value, reason: &Value) -> String {
    let exact = serde_json::to_string(&granted_permissions(permissions)).unwrap_or_default();
    let prefix = match reason.as_str().map(trim) {
        Some(text) if !text.is_empty() => format!("{text} — "),
        _ => String::new(),
    };
    format!("{prefix}Requested permissions: {exact}")
}

pub(super) fn bounded_label(value: &Value) -> Option<String> {
    let label = trim(value.as_str()?);
    let controlled = label
        .chars()
        .any(|c| (c as u32) <= 0x1f || c as u32 == 0x7f);
    (!label.is_empty() && label.encode_utf16().count() <= 160 && !controlled)
        .then(|| label.to_owned())
}

impl Core {
    pub fn new(
        route: Route,
        command_cwd: Option<String>,
        approval_mode: &str,
        steer_timeout: Duration,
        notice_plan: bool,
        ids: Box<dyn FnMut() -> String + Send>,
    ) -> Self {
        let mut mode = approval_mode.chars();
        let retry_mode = mode
            .next()
            .map(|c| c.to_uppercase().collect::<String>() + mode.as_str())
            .unwrap_or_default();
        Self {
            effects: Vec::new(),
            flow: None,
            completion: None,
            codex_thread_id: None,
            codex_turn_id: None,
            settled: false,
            abandoned: false,
            stop_requested: false,
            interrupt_requested: false,
            resumed_native_thread: false,
            forget_login: false,
            login: None,
            relaunch_request: None,
            auth_recovery: false,
            startup: Default::default(),
            rollout: None,
            stderr: String::new(),
            stderr_since_output: String::new(),
            route,
            command_cwd,
            next_id: 1,
            waiting: HashMap::new(),
            starting_native_turn: false,
            early: Vec::new(),
            asks: Vec::new(),
            usage: None,
            usage_baseline: None,
            usage_total: None,
            reused: false,
            last_text: String::new(),
            saw_stream_delta: false,
            streamed: false,
            last_error: String::new(),
            last_error_setup: false,
            retry_error: String::new(),
            invalid_encrypted: false,
            invalidated_session_id: None,
            seen_reviews: HashSet::new(),
            review_warning: false,
            timed_out_review: false,
            last_plan: None,
            retry_mode,
            steer_timeout,
            notice_plan,
            child_exited: false,
            compacted: false,
            interrupt_done: false,
            ids,
        }
    }

    /// Carries on the request ids, native thread and token total of a kept process.
    pub fn carry(&mut self, next_id: i64, thread: &str, usage_total: Option<Usage>) {
        self.reused = true;
        self.next_id = next_id;
        self.codex_thread_id = Some(thread.to_owned());
        self.resumed_native_thread = true;
        self.usage_total = usage_total.clone();
        self.usage_baseline = usage_total;
    }

    pub fn next_id(&self) -> i64 {
        self.next_id
    }

    pub fn usage_total(&self) -> Option<Usage> {
        self.usage_total.clone()
    }

    pub fn emit(&mut self, fields: Fields) {
        self.effects.push(Effect::Emit(fields));
    }

    pub fn write(&mut self, message: Value) {
        self.effects.push(Effect::Write(message));
    }

    pub fn notice_error(&mut self, fields: Fields) {
        self.emit(with(event("runtime.error", json!({})), fields));
    }

    pub fn saw_stream_delta(&self) -> bool {
        self.saw_stream_delta
    }

    pub fn early_empty(&self) -> bool {
        self.early.is_empty()
    }

    pub fn early_ran_tool(&self) -> bool {
        self.early.iter().any(|note| {
            ["commandExecution", "fileChange", "mcpToolCall", "webSearch"]
                .contains(&note["params"]["item"]["type"].as_str().unwrap_or_default())
        })
    }

    pub fn begin_native_turn(&mut self) {
        self.starting_native_turn = true;
    }

    pub fn state_invalid_encrypted(&self) -> bool {
        self.invalid_encrypted
    }

    pub fn note_invalid_encrypted(&mut self, session: Option<String>) {
        self.invalid_encrypted = true;
        if let Some(session) = session {
            self.invalidated_session_id = Some(session);
        }
    }

    /// The thread to name when an invalid-encrypted-content refusal ends this turn.
    pub fn broken_session(&self, cursor: Option<&str>) -> Option<String> {
        if self.resumed_native_thread {
            self.codex_thread_id.clone()
        } else if self.codex_thread_id.is_none() {
            cursor.map(str::to_owned)
        } else {
            None
        }
    }

    pub fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        flow: bool,
        now: Instant,
    ) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        let pending = if flow {
            Pending::Flow {
                method: method.to_owned(),
                requested_thread: (method == "thread/resume")
                    .then(|| params["threadId"].as_str().map(str::to_owned))
                    .flatten(),
            }
        } else {
            Pending::Interrupt
        };
        self.track(id, method, timeout, pending, now);
        self.write(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    fn track(&mut self, id: i64, method: &str, timeout: Duration, pending: Pending, now: Instant) {
        let ms = timeout.as_millis() as u64;
        self.waiting.insert(
            id,
            Waiting {
                pending,
                method: method.to_owned(),
                ms,
                deadline: now + timeout,
            },
        );
    }

    pub fn steer(&mut self, text: &str, tx: oneshot::Sender<SteerOutcome>, now: Instant) {
        match self.steer_params(text) {
            Some(params) => {
                let id = self.next_id;
                self.next_id += 1;
                self.track(
                    id,
                    "turn/steer",
                    self.steer_timeout,
                    Pending::Steer(tx),
                    now,
                );
                self.write(
                    json!({"jsonrpc": "2.0", "id": id, "method": "turn/steer", "params": params}),
                );
            }
            None => drop(tx.send(SteerOutcome::Refused)),
        }
    }

    fn steer_params(&self, text: &str) -> Option<Value> {
        if self.settled || self.abandoned || self.stop_requested || self.child_exited {
            return None;
        }
        Some(json!({
            "threadId": self.codex_thread_id.as_ref()?,
            "input": [{"type": "text", "text": text}],
            "expectedTurnId": self.codex_turn_id.as_ref()?,
        }))
    }

    pub fn interrupt_params(&self) -> Option<Value> {
        Some(
            json!({"threadId": self.codex_thread_id.as_ref()?, "turnId": self.codex_turn_id.as_ref()?}),
        )
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        let asks = self.asks.iter().filter_map(|ask| ask.deadline);
        let waiting = self.waiting.values().map(|waiting| waiting.deadline);
        asks.chain(waiting).min()
    }

    pub fn tick(&mut self, now: Instant) {
        if self.settled || self.abandoned {
            return;
        }
        let due: Vec<i64> = self
            .waiting
            .iter()
            .filter(|(_, waiting)| waiting.deadline <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in due {
            if let Some(waiting) = self.waiting.remove(&id) {
                let failure = Failure::Timeout {
                    method: waiting.method.clone(),
                    ms: waiting.ms,
                };
                self.resolve(waiting.pending, Err(failure));
            }
        }
        let expired: Vec<String> = self
            .asks
            .iter()
            .filter(|ask| ask.deadline.is_some_and(|at| at <= now))
            .map(|ask| ask.request_id.clone())
            .collect();
        for request_id in expired {
            self.finish_ask(
                &request_id,
                Decision::Deny,
                Some(DENY_TIMEOUT_NOTE),
                Source::Timeout,
            );
        }
    }

    pub fn on_line(&mut self, line: &str, now: Instant) {
        if is_blank(line) {
            return;
        }
        let Ok(message) = crate::json_input::from_str::<Value>(line) else {
            return;
        };
        self.stderr_since_output.clear();
        if self.abandoned || self.settled {
            return;
        }
        let Some(message) = message.as_object() else {
            return;
        };
        let has_id = message.get("id").is_some();
        let answered = message.get("result").is_some() || message.get("error").is_some();
        if has_id && answered {
            self.on_response(message);
        } else if has_id && message.get("method").is_some_and(truthy) {
            self.server_request(&Value::Object(message.clone()), now);
        } else if message.get("method").is_some_and(truthy) {
            self.notification(&Value::Object(message.clone()));
        }
    }

    fn on_response(&mut self, message: &Fields) {
        let Some(id) = message["id"]
            .as_f64()
            .filter(|n| n.fract() == 0.0)
            .map(|n| n as i64)
        else {
            return;
        };
        let Some(waiting) = self.waiting.remove(&id) else {
            return;
        };
        let outcome = match message.get("error").filter(|error| truthy(error)) {
            Some(error) => {
                let said = error.get("message").filter(|m| !m.is_null()).map(js_string);
                let message =
                    said.unwrap_or_else(|| serde_json::to_string(error).unwrap_or_default());
                Err(Failure::Rpc {
                    message,
                    error: error.clone(),
                })
            }
            None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
        };
        self.resolve(waiting.pending, outcome);
    }

    fn resolve(&mut self, pending: Pending, outcome: Result<Value, Failure>) {
        match pending {
            Pending::Interrupt => self.interrupt_done = true,
            Pending::Steer(tx) => {
                let result = match outcome {
                    Ok(_) => SteerOutcome::Steered,
                    Err(_) if self.settled => SteerOutcome::Indeterminate,
                    Err(failure) if failure.message().contains("timed out") => {
                        SteerOutcome::Indeterminate
                    }
                    Err(_) => SteerOutcome::Refused,
                };
                let _ = tx.send(result);
            }
            Pending::AsyncAnswer { request_id, tx } => {
                let refused = outcome.is_err() && !self.settled && !outcome_timed_out(&outcome);
                if refused {
                    self.emit(event(
                        "request.resolved",
                        json!({"requestId": request_id, "behavior": "deny", "source": "system"}),
                    ));
                    let _ = tx.send(Respond::Unavailable);
                } else {
                    self.emit(event(
                        "request.resolved",
                        json!({"requestId": request_id, "behavior": "answer", "source": "user"}),
                    ));
                    let _ = tx.send(Respond::Answered);
                }
            }
            Pending::Flow {
                method,
                requested_thread,
            } => self.resolve_flow(&method, requested_thread, outcome),
        }
    }

    fn resolve_flow(
        &mut self,
        method: &str,
        requested_thread: Option<String>,
        outcome: Result<Value, Failure>,
    ) {
        let value = match outcome {
            Ok(value) => value,
            Err(failure) => {
                self.flow = Some(Err(failure));
                return;
            }
        };
        if method == "thread/start" || method == "thread/resume" {
            self.rollout = super::rollout::mark(&value["thread"]["path"]);
            match non_empty_str(&value["thread"]["id"]) {
                Some(id) => self.codex_thread_id = Some(id.to_owned()),
                None => {
                    if let Some(id) = requested_thread.filter(|id| !id.is_empty()) {
                        self.codex_thread_id = Some(id);
                    }
                }
            }
        }
        if method == "turn/start" {
            let Some(id) = non_empty_str(&value["turn"]["id"]) else {
                self.flow = Some(Err(Failure::Plain(
                    "Codex did not return a native turn id".into(),
                )));
                return;
            };
            self.codex_turn_id = Some(id.to_owned());
            self.starting_native_turn = false;
            for note in std::mem::take(&mut self.early) {
                if self.settled || self.abandoned {
                    break;
                }
                self.notification(&note);
            }
        }
        self.flow = Some(Ok(value));
    }

    pub fn settle(&mut self, ok: bool, stop_reason: Option<String>) {
        if self.settled {
            return;
        }
        self.settled = true;
        self.stop_requested = true;
        let open: Vec<String> = self.asks.iter().map(|ask| ask.request_id.clone()).collect();
        for request_id in open {
            self.finish_ask(
                &request_id,
                Decision::Deny,
                Some("OpenMausBot: the turn ended"),
                Source::System,
            );
        }
        let waiting: Vec<_> = self.waiting.drain().collect();
        for (_, waiting) in waiting {
            match waiting.pending {
                Pending::Flow { .. } => {
                    if self.flow.is_none() {
                        self.flow = Some(Err(Failure::Settled));
                    }
                }
                other => self.resolve(other, Err(Failure::Settled)),
            }
        }
        self.completion = Some(Completion { ok, stop_reason });
    }

    pub fn completed_event(&self) -> Option<Fields> {
        let done = self.completion.as_ref()?;
        let mut fields = event(
            "turn.completed",
            json!({"ok": done.ok, "stopReason": done.stop_reason, "cost": null}),
        );
        if let Some(usage) = &self.usage {
            let mut shown = json!({"input": number(usage.input), "output": number(usage.output)});
            if let Some(cached) = usage.cached_input {
                shown["cachedInput"] = number(cached);
            }
            fields.insert("usage".into(), shown);
        }
        if !done.ok
            && let Some(session) = &self.invalidated_session_id
        {
            fields.insert("invalidatedSessionId".into(), json!(session));
        }
        Some(fields)
    }

    pub fn abandon(&mut self) {
        self.abandoned = true;
    }

    fn new_id(&mut self) -> String {
        (self.ids)()
    }

    pub fn closed(
        &mut self,
        code: Option<i32>,
        signal: Option<&str>,
        attempt: u32,
        max_attempts: u32,
    ) -> Closed {
        if self.abandoned {
            return Closed::Settled;
        }
        if self.settled {
            return Closed::Settled;
        }
        if self.stop_requested {
            self.settle(false, Some("interrupted".into()));
            return Closed::Settled;
        }
        let recent = trim(&self.stderr_since_output).to_owned();
        let had_streamed_output = self.codex_turn_id.is_some() || self.saw_stream_delta;
        let verdict = if signal.is_some() {
            errors::Verdict {
                transient: false,
                reason: "interrupted",
            }
        } else {
            errors::classify(&recent, Some(code))
        };
        let code_text = code.map_or("null".to_owned(), |code| code.to_string());
        let signal_text = signal
            .map(|name| format!(" (signal {name})"))
            .unwrap_or_default();
        let tail = if !recent.is_empty() {
            format!(": {}", last_utf16(&recent, 300))
        } else if had_streamed_output && !trim(&self.stderr).is_empty() {
            "; no stderr after the last app-server output".to_owned()
        } else {
            String::new()
        };
        let message = format!("codex exited {code_text}{signal_text} before turn/completed{tail}");
        if self.codex_turn_id.is_none()
            && self.early.is_empty()
            && (self.reused || verdict.transient && attempt < max_attempts - 1)
        {
            if self.reused {
                return Closed::Relaunch(Relaunch::quiet());
            }
            return Closed::Relaunch(Relaunch {
                reason: verdict.reason.to_owned(),
                message,
                failed_stop: "exit_before_result",
                quiet: false,
            });
        }
        self.notice_error(fields_of(json!({"message": message})));
        self.settle(false, Some("exit_before_result".into()));
        Closed::Settled
    }

    pub fn spawn_failed(&mut self, failure: Fields) {
        if self.abandoned {
            return;
        }
        self.notice_error(failure);
        self.settle(false, Some("spawn_error".into()));
    }

    pub fn respond(
        &mut self,
        request_id: &str,
        decision: Decision,
        message: Option<&str>,
        tx: oneshot::Sender<Respond>,
        now: Instant,
    ) {
        let Some(ask) = self.asks.iter().find(|ask| ask.request_id == request_id) else {
            let _ = tx.send(Respond::Unavailable);
            return;
        };
        if matches!(ask.reply, Reply::Async) {
            self.answer_async(request_id, decision, message, tx, now);
            return;
        }
        let form = matches!(ask.reply, Reply::Form(_));
        let answered = self.finish_ask(request_id, decision, message, Source::User);
        let _ = tx.send(match decision {
            _ if form && !answered => Respond::Rejected,
            Decision::Allow => Respond::AllowedOnce,
            Decision::Answer => Respond::Answered,
            Decision::Deny => Respond::Rejected,
        });
    }

    fn answer_async(
        &mut self,
        request_id: &str,
        decision: Decision,
        message: Option<&str>,
        tx: oneshot::Sender<Respond>,
        now: Instant,
    ) {
        self.asks.retain(|ask| ask.request_id != request_id);
        let text = message.filter(|text| !is_blank(text));
        let Some(text) = text.filter(|_| decision == Decision::Answer) else {
            self.emit(event(
                "request.resolved",
                json!({"requestId": request_id, "behavior": "deny", "source": "user"}),
            ));
            let _ = tx.send(Respond::Rejected);
            return;
        };
        match self.steer_params(text) {
            Some(params) => {
                let id = self.next_id;
                self.next_id += 1;
                self.track(
                    id,
                    "turn/steer",
                    self.steer_timeout,
                    Pending::AsyncAnswer {
                        request_id: request_id.to_owned(),
                        tx,
                    },
                    now,
                );
                self.write(
                    json!({"jsonrpc": "2.0", "id": id, "method": "turn/steer", "params": params}),
                );
            }
            None => {
                self.emit(event(
                    "request.resolved",
                    json!({"requestId": request_id, "behavior": "deny", "source": "system"}),
                ));
                let _ = tx.send(Respond::Unavailable);
            }
        }
    }
}

fn outcome_timed_out(outcome: &Result<Value, Failure>) -> bool {
    matches!(outcome, Err(failure) if failure.message().contains("timed out"))
}

pub(super) fn fields_of(value: Value) -> Fields {
    match value {
        Value::Object(map) => map,
        _ => Fields::new(),
    }
}

mod events;
