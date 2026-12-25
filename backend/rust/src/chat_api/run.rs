//! One turn: the request and retry loop, the tool loop, and the cards. Pinned Node: `createOpenAIChatRuntime` in
//! `openai-chat.ts`, `chat-tool-approval.ts`, `tool-failure.ts`.
//!
//! Security invariant: a tool that asks runs only after an explicit `Decision::Allow` for its own card; a deny, an
//! answer, a deadline, an interrupt and a dropped handle never run it.
use super::announce::announces_action;
use super::ask;
use super::errors::{Verdict, classify};
use super::http::{self, FAILED};
use super::mask::Secrets;
use super::preview::tool_detail_preview;
use super::protocol::{
    Completion, Fault, Kind, Refusal, ToolCall, Usage, http_fault, refused_call_failure,
    replayable, route_refusal, tool_arguments,
};
use super::provider::{Engine, Provider, is_openai_address};
use super::repeat::RepeatGuard;
use super::replay::{Outputs, Replay};
use super::reply::{ChatStream, Reading, ResponsesStream, responses_request, whole};
use super::text::{slice_utf16, utf16_len};
use super::tools::{Mount, Session, window_of};
use super::{Config, Handle, Host, Sink, Turn};
use crate::codex::{Decision, Respond, SteerOutcome};
use crate::engine::claude_invocation::Entries;
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

const PERMISSION_WAIT: Duration = Duration::from_secs(15 * 60);
const CALL_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const MAX_ATTEMPTS: u32 = 3;
const MAX_CONTINUATIONS: u32 = 8;
const MAX_NUDGES: u32 = 3;
const LOCAL_CORRECTIVE_ROUNDS: u32 = 2;
const ERROR_BODY: usize = 64 * 1024;
const JSON_BODY: usize = 8 * 1024 * 1024;
const CUT_REPLY_NOTE: &str =
    "[OpenMausBot: your reply was cut at the output limit. Continue exactly where you stopped.]";
const CORRECTIVE_ROUND: &str = "[OpenMausBot: a tool call in this turn failed (its result is marked ok:false). Re-run the failed operations with corrected inputs where possible, check the results, then give your final answer. Do not report results you did not get.]";
const NUDGE: &str = "You said what you would do next but called no tool. Use your tools for only the remaining work, or reply with verified results if nothing is left to do. Never repeat an operation that succeeded, was denied, or may already have taken effect; inspect its state instead. Do not retry a destructive operation.";
const REFUSED: &str = "Permission denied or expired; the tool was not executed. Tell the person in one line what you did not do, offer the simplest other way (for a file: drag it into the chat or paste its text), and say what you will deliver once you have it.";
const UNANSWERED: &str = "The person did not answer this question. Do not guess an answer; ask again later or proceed without it.";
const MALFORMED_QUESTION: &str = "The ask_user arguments are malformed: pass a JSON object with a questions array of one to six questions, each with a question string and at most twelve options carrying a label. Ask again with valid arguments.";
const INTERRUPTED_TOOL: &str = "Tool interrupted; an operation already dispatched may have taken effect. Verify its state before retrying.";

const UNREAD: &str =
    "This turn ended before the model read a message sent while it ran. Send that message again.";

static EVENTS: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, PartialEq)]
enum Route {
    Chat,
    Responses,
    /// Chat Completions with reasoning switched off, where tools need that.
    ReasoningOff,
}

#[derive(Default)]
struct Learned {
    routes: HashMap<String, Route>,
    no_summaries: HashSet<String>,
    no_reasoning_replay: HashSet<String>,
}

pub(super) struct Shared {
    host: Host,
    engine: Engine,
    config: Config,
    active: Mutex<HashSet<String>>,
    replay: Mutex<Replay>,
    learned: Mutex<Learned>,
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    pub fn new(host: Host, engine: Engine, config: Config) -> Self {
        Self {
            host,
            engine,
            config,
            active: Mutex::default(),
            replay: Mutex::default(),
            learned: Mutex::default(),
        }
    }

    pub fn forget(&self, threads: &[String]) {
        locked(&self.replay).forget(threads);
    }

    #[cfg(test)]
    pub fn kept_threads(&self) -> usize {
        locked(&self.replay).len()
    }

    pub fn active_threads(&self) -> HashSet<String> {
        locked(&self.active).clone()
    }
}

struct Running {
    shared: Arc<Shared>,
    thread: String,
}

impl Drop for Running {
    fn drop(&mut self) {
        locked(&self.shared.active).remove(&self.thread);
    }
}

pub(super) enum Control {
    Interrupt(oneshot::Sender<()>),
    Steer(String, oneshot::Sender<SteerOutcome>),
    Respond {
        request_id: String,
        decision: Decision,
        message: Option<String>,
        tx: oneshot::Sender<Respond>,
    },
}

/// What a card was closed with.
enum Answered {
    Allowed,
    Said(String),
    Denied(&'static str),
}

struct Controls {
    receiver: mpsc::UnboundedReceiver<Control>,
    open: bool,
    stopped: bool,
    acknowledge: Vec<oneshot::Sender<()>>,
    /// Said into the running turn, read before the next request and never in the middle of a tool batch.
    asides: Vec<String>,
}

impl Controls {
    fn take(&mut self, control: Option<Control>) {
        match control {
            Some(Control::Interrupt(tx)) => {
                self.stopped = true;
                self.acknowledge.push(tx);
            }
            Some(Control::Respond { tx, .. }) => {
                let _ = tx.send(Respond::Unavailable);
            }
            Some(Control::Steer(text, tx)) => {
                let _ = tx.send(if self.stopped {
                    SteerOutcome::Refused
                } else {
                    self.asides.push(text);
                    SteerOutcome::Steered
                });
            }
            None => self.open = false,
        }
    }

    /// `None` once the turn is interrupted; the work is dropped.
    async fn run<T>(&mut self, work: impl Future<Output = T>) -> Option<T> {
        tokio::pin!(work);
        while !self.stopped {
            tokio::select! {
                biased;
                control = self.receiver.recv(), if self.open => self.take(control),
                out = &mut work => return Some(out),
            }
        }
        None
    }

    /// Waits for the person. A permission card settles only on allow or deny, a question only on a real reply.
    async fn card(&mut self, request: &str, question: bool) -> Answered {
        let deadline = tokio::time::Instant::now() + PERMISSION_WAIT;
        while !self.stopped {
            let control = tokio::select! {
                biased;
                control = self.receiver.recv(), if self.open => control,
                () = tokio::time::sleep_until(deadline), if !question => {
                    return Answered::Denied("timeout");
                }
                // Nobody is left to answer.
                () = std::future::ready(()), if !self.open => return Answered::Denied("system"),
            };
            match control {
                Some(Control::Respond {
                    request_id,
                    decision,
                    message,
                    tx,
                }) if request_id == request => {
                    let (answer, said) = match (decision, message) {
                        (Decision::Deny, _) => (Answered::Denied("user"), Respond::Rejected),
                        (Decision::Allow, _) if !question => {
                            (Answered::Allowed, Respond::AllowedOnce)
                        }
                        (Decision::Answer, Some(message))
                            if question && !message.trim().is_empty() =>
                        {
                            (Answered::Said(message), Respond::Answered)
                        }
                        _ => {
                            let _ = tx.send(Respond::Unavailable);
                            continue;
                        }
                    };
                    let _ = tx.send(said);
                    return answer;
                }
                control => self.take(control),
            }
        }
        Answered::Denied("system")
    }
}

struct Emitter {
    kind: &'static str,
    thread: String,
    turn: String,
    sink: Sink,
}

impl Emitter {
    fn emit(&self, fields: Value) {
        let count = EVENTS.fetch_add(1, Ordering::Relaxed);
        let now = jiff::Timestamp::now();
        let mut event = Map::new();
        event.insert(
            "eventId".into(),
            json!(format!("ev-api-{}-{count}", now.as_millisecond())),
        );
        event.insert("provider".into(), json!(self.kind));
        event.insert("threadId".into(), json!(self.thread));
        event.insert("turnId".into(), json!(self.turn));
        event.insert(
            "createdAt".into(),
            json!(now.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()),
        );
        if let Value::Object(fields) = fields {
            event.extend(fields);
        }
        (self.sink)(Value::Object(event));
    }
}

/// What a tool server inherits. Security: also without the variable this instance's key was read from, under whatever
/// name, which is stricter than Node; a server's own `env` goes on top.
pub(super) fn tool_env(host: &Host, config: &Config, key: &str) -> Entries<String> {
    let mut env = host.env.clone();
    crate::engine::claude_invocation::strip_credentials(&mut env);
    let named = config.0.get("apiKeyEnv").and_then(Value::as_str);
    let holding: Vec<String> = env
        .iter()
        .filter(|(name, value)| named == Some(name) || (!key.is_empty() && value.trim() == key))
        .map(|(name, _)| name.to_owned())
        .collect();
    for name in holding {
        env.remove(&name);
    }
    env.set("PATH", host.augmented_path.clone());
    env
}

/// What was settled before the turn started.
struct Prepared {
    provider: Provider,
    model: String,
    secrets: Secrets,
}

/// Security: everything that could refuse a turn without a request being sent.
fn prepare(shared: &Shared, turn: &Turn) -> Result<Prepared, String> {
    if turn.approval_mode.as_deref() != Some("ask") {
        return Err("This driver only runs at the Ask approval level for now.".into());
    }
    let env = &shared.host.env;
    let set = |name: &str| env.get(name).is_some_and(|value| !value.is_empty());
    if set("NODE_USE_ENV_PROXY")
        && ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"]
            .into_iter()
            .any(set)
    {
        return Err("A proxy is not supported by this driver yet.".into());
    }
    if set("NODE_EXTRA_CA_CERTS") {
        return Err("An extra certificate authority is not supported by this driver yet.".into());
    }
    let provider = Provider::resolve(&shared.host, shared.engine, &shared.config)?;
    if provider.key.is_empty() {
        return Err(provider.missing_key);
    }
    provider.check_variant(turn.variant.as_deref())?;
    let model = turn
        .model
        .clone()
        .or_else(|| provider.default_model.clone())
        .ok_or("Pick a model for this bot.")?;
    if provider.refits_schemas(&model) {
        return Err("Moonshot models are not supported by this driver yet.".into());
    }
    let mut secrets = Secrets::default();
    secrets.add(&provider.key);
    for (_, server, _) in turn.servers.all() {
        for (key, value) in &server.env {
            let key = key.to_ascii_lowercase();
            if ["key", "token", "password", "secret", "authorization"]
                .iter()
                .any(|mark| key.contains(mark))
            {
                secrets.add(value);
            }
        }
    }
    Ok(Prepared {
        provider,
        model,
        secrets,
    })
}

pub(super) fn send_turn(shared: &Arc<Shared>, turn: Turn, sink: Sink) -> Result<Handle, String> {
    let prepared = prepare(shared, &turn)?;
    let running = {
        let mut active = locked(&shared.active);
        if !active.insert(turn.thread_id.clone()) {
            return Err("a turn is already running on this thread".into());
        }
        Running {
            shared: shared.clone(),
            thread: turn.thread_id.clone(),
        }
    };
    let turn_id = uuid::Uuid::new_v4().to_string();
    let (control, receiver) = mpsc::unbounded_channel();
    let (done_tx, done) = oneshot::channel();
    let handle = Handle {
        turn_id: turn_id.clone(),
        control,
        done,
    };
    let emitter = Emitter {
        kind: prepared.provider.engine.kind(),
        thread: turn.thread_id.clone(),
        turn: turn_id,
        sink,
    };
    emitter.emit(json!({"type": "turn.started"}));
    let shared = shared.clone();
    tokio::spawn(async move {
        let mut controls = Controls {
            receiver,
            open: true,
            stopped: false,
            acknowledge: Vec::new(),
            asides: Vec::new(),
        };
        Runner::new(&shared, turn, prepared, emitter)
            .run(&mut controls)
            .await;
        drop(running);
        drop(controls);
        let _ = done_tx.send(());
    });
    Ok(handle)
}

/// Why a turn ended short of a finished reply.
struct Stop {
    reason: &'static str,
    message: String,
}

fn stop(message: impl Into<String>) -> Stop {
    Stop {
        reason: "error",
        message: message.into(),
    }
}

fn interrupted() -> Stop {
    Stop {
        reason: "interrupted",
        message: "This operation was aborted".into(),
    }
}

impl From<Fault> for Stop {
    fn from(fault: Fault) -> Self {
        stop(fault.message)
    }
}

struct Runner<'a> {
    shared: &'a Shared,
    turn: Turn,
    provider: Provider,
    model: String,
    secrets: Secrets,
    emitter: Emitter,
    messages: Vec<Value>,
    outputs: Outputs,
    definitions: Vec<Value>,
    session: Session,
    usage: Usage,
    has_usage: bool,
    seen: HashSet<String>,
    denials: Vec<String>,
    failed: Vec<String>,
    tool_failed: bool,
    replied_before_failure: bool,
    refused_after_reply: bool,
    unrefused: u32,
    replies: Vec<String>,
    /// The reply being built across output-limit continuations.
    answer: String,
    repeats: Option<RepeatGuard>,
    /// Said into the turn and put in a request the model has not answered yet.
    unread: bool,
}

/// One request's text, and whether any of it reached the person.
#[derive(Default)]
struct Streamed {
    any: bool,
    answer: bool,
    /// The tail held back as a possible start of a secret, for text and reasoning.
    held: [String; 2],
}

fn delta(
    emitter: &Emitter,
    secrets: &Secrets,
    held: &mut String,
    text: &str,
    kind: &str,
    flush: bool,
) {
    let (visible, tail) = secrets.halves(&format!("{held}{text}"), flush);
    *held = tail;
    if !visible.is_empty() {
        emitter.emit(json!({"type": "content.delta", "streamKind": kind, "delta": visible}));
    }
}

fn backoff(attempt: u32) -> u64 {
    let base = [1_000, 3_000, 8_000][attempt.min(2) as usize];
    let jitter = u64::from(uuid::Uuid::new_v4().as_bytes()[0]);
    base * 3 / 4 + base * jitter / 510
}

impl<'a> Runner<'a> {
    fn new(shared: &'a Shared, turn: Turn, prepared: Prepared, emitter: Emitter) -> Self {
        let repeats = prepared.provider.local.then(RepeatGuard::default);
        Self {
            shared,
            turn,
            provider: prepared.provider,
            model: prepared.model,
            secrets: prepared.secrets,
            emitter,
            messages: Vec::new(),
            outputs: Outputs::new(),
            definitions: Vec::new(),
            session: Session::default(),
            usage: Usage::default(),
            has_usage: false,
            seen: HashSet::new(),
            denials: Vec::new(),
            failed: Vec::new(),
            tool_failed: false,
            replied_before_failure: false,
            refused_after_reply: false,
            unrefused: 0,
            replies: Vec::new(),
            answer: String::new(),
            repeats,
            unread: false,
        }
    }

    fn end_answer(&mut self) {
        if self.answer.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.answer);
        self.emitter
            .emit(json!({"type": "item.completed", "itemType": "assistant_text", "text": text}));
        self.replies.push(text);
    }

    async fn run(mut self, controls: &mut Controls) {
        self.emitter
            .emit(json!({"type": "session.started", "sessionId": null, "model": self.model}));
        let (history, outputs, record) = locked(&self.shared.replay).replay(
            &format!(
                "{}\u{0}{}",
                self.turn.thread_id,
                self.turn.bot_id.as_deref().unwrap_or_default()
            ),
            &self.turn.transcript,
            &self.model,
            &self.turn.text,
        );
        if let Some(system) = self
            .turn
            .system
            .as_ref()
            .filter(|system| !system.is_empty())
        {
            self.messages
                .push(json!({"role": "system", "content": system}));
        }
        let offset = self.messages.len();
        self.outputs = outputs
            .into_iter()
            .map(|(at, items)| (at + offset, items))
            .collect();
        self.messages.extend(history);
        let asked = self.messages.len();
        self.messages
            .push(json!({"role": "user", "content": self.turn.text}));

        let outcome = self.rounds(controls).await;
        self.end_answer();
        self.session.close().await;
        let stopped = controls.stopped;
        let (ok, stop_reason, failure) = match outcome {
            _ if stopped => (false, Some("interrupted"), None),
            Ok(()) => (true, None, None),
            Err(stop) => (false, Some(stop.reason), Some(stop.message)),
        };
        if ok {
            let tail = self.messages.split_off(asked + 1);
            let outputs = self
                .outputs
                .iter()
                .filter_map(|(at, items)| Some((at.checked_sub(asked + 1)?, items.clone())))
                .collect();
            locked(&self.shared.replay).keep(
                record,
                &self.model,
                tail,
                outputs,
                self.replies.clone(),
            );
        }
        if !ok && (self.unread || !controls.asides.is_empty()) {
            self.emitter
                .emit(json!({"type": "runtime.notice", "message": UNREAD}));
        }
        if let Some(failure) = failure {
            let mut event = json!({"type": "runtime.error",
                "message": slice_utf16(&self.secrets.safe(&failure), 2_000), "terminal": true});
            if stop_reason == Some("tool_error") {
                event["partial"] = json!(true);
                if self.refused_after_reply && self.unrefused == 0 {
                    event["refusedAfterReply"] = json!(true);
                }
            }
            self.emitter.emit(event);
        }
        let mut completed =
            json!({"type": "turn.completed", "ok": ok, "stopReason": stop_reason, "cost": null});
        if self.has_usage && (self.provider.include_usage || !self.seen.is_empty()) {
            completed["usage"] = usage_value(&self.usage);
        }
        if !self.denials.is_empty() {
            completed["denials"] = json!(self.denials);
        }
        self.emitter.emit(completed);
    }

    async fn mount(&mut self, controls: &mut Controls) -> Result<(), Stop> {
        if !self.provider.tools {
            return Ok(());
        }
        let env = tool_env(&self.shared.host, &self.shared.config, &self.provider.key);
        let mount = Mount {
            env: &env,
            computer_use: self.provider.computer_use,
            tool_limit: self.provider.tool_limit(),
            context_window: Some(window_of(self.provider.window(&self.model), &self.model)),
        };
        let session = controls
            .run(Session::mount(&self.turn.servers, mount))
            .await
            .ok_or_else(interrupted)?
            .map_err(stop)?;
        for notice in &session.notices {
            self.emitter
                .emit(json!({"type": "runtime.notice", "message": self.secrets.safe(notice)}));
        }
        self.definitions = session.definitions.clone();
        if !self
            .definitions
            .iter()
            .any(|tool| tool["function"]["name"] == ask::TOOL)
        {
            self.definitions.push(ask::definition());
        }
        self.session = session;
        Ok(())
    }

    async fn rounds(&mut self, controls: &mut Controls) -> Result<(), Stop> {
        self.mount(controls).await?;
        let max_calls = self
            .shared
            .host
            .max_turn_tool_calls
            .filter(|max| (10..=1_000).contains(max))
            .unwrap_or(200);
        let (mut continuations, mut nudges, mut corrective) = (0, 0, 0);
        let mut calls_at_nudge = None;
        let mut carried = [String::new(), String::new()];
        for round in 0.. {
            if controls.stopped {
                return Err(interrupted());
            }
            let said = std::mem::take(&mut controls.asides);
            if !said.is_empty() {
                self.unread = true;
                self.messages
                    .push(json!({"role": "user", "content": said.join("\n\n")}));
            }
            let (completion, mut streamed) = self.request(controls, round, &carried).await?;
            self.unread = false;
            let local_tools = self.provider.local && !self.definitions.is_empty();
            let cut = completion.tool_calls.is_empty()
                && completion.finish.as_deref() == Some("length")
                && !(completion.text.trim().is_empty() && completion.reasoning.trim().is_empty())
                && !local_tools;
            let will_continue = cut && continuations < MAX_CONTINUATIONS;
            for (at, kind) in ["assistant_text", "reasoning_text"].into_iter().enumerate() {
                delta(
                    &self.emitter,
                    &self.secrets,
                    &mut streamed.held[at],
                    "",
                    kind,
                    !will_continue,
                );
            }
            let prefix = std::mem::take(&mut carried[0]);
            if will_continue {
                carried[0] = self
                    .secrets
                    .halves(&format!("{prefix}{}", completion.text), false)
                    .1;
                carried[1] = std::mem::take(&mut streamed.held[1]);
            } else {
                carried[1].clear();
            }
            if let Some(used) = completion.usage {
                self.usage.input += used.input;
                self.usage.output += used.output;
                if let Some(cached) = used.cached_input {
                    self.usage.cached_input = Some(self.usage.cached_input.unwrap_or(0.0) + cached);
                }
                self.has_usage = true;
                let mut event = usage_value(&self.usage);
                event["type"] = json!("thread.token-usage.updated");
                event["contextTokens"] = number(used.input + used.output);
                if let Some(window) = self.provider.window(&self.model) {
                    event["contextWindow"] = json!(window);
                }
                self.emitter.emit(event);
            }
            let text_said = !completion.text.trim().is_empty();
            // Reasoning on a tool-call round belongs to the protocol, not a final reply.
            let reply = if text_said {
                completion.text.clone()
            } else if !completion.tool_calls.is_empty()
                || completion.finish.as_deref() == Some("length")
            {
                String::new()
            } else {
                completion.reasoning.clone()
            };
            let shown = if !prefix.is_empty() || will_continue || text_said {
                self.secrets
                    .halves(&format!("{prefix}{}", completion.text), !will_continue)
                    .0
            } else {
                self.secrets.safe(&reply)
            };
            let replied = !reply.trim().is_empty() || !prefix.is_empty();
            if replied {
                self.answer.push_str(&shown);
            }
            if !will_continue {
                self.end_answer();
            }
            if controls.stopped {
                return Err(interrupted());
            }
            if completion.tool_calls.is_empty() {
                if cut {
                    if !will_continue {
                        return Err(stop(format!(
                            "The reply was still cut at the output limit after {MAX_CONTINUATIONS} continuations; the turn was stopped."
                        )));
                    }
                    continuations += 1;
                    self.push_reply(&completion, json!(completion.text), &[]);
                    self.messages
                        .push(json!({"role": "user", "content": CUT_REPLY_NOTE}));
                    continue;
                }
                if reply.trim().is_empty() {
                    return Err(stop("provider returned an empty response"));
                }
                if let Some(reason) = completion.finish.as_deref().filter(|r| *r != "stop") {
                    return Err(stop(format!(
                        "provider did not finish the response ({reason})"
                    )));
                }
                if self.tool_failed {
                    let limit = if self.provider.local {
                        LOCAL_CORRECTIVE_ROUNDS
                    } else {
                        0
                    };
                    if self.denials.is_empty() && corrective < limit {
                        corrective += 1;
                        self.messages
                            .push(json!({"role": "user", "content": CORRECTIVE_ROUND}));
                        continue;
                    }
                    let refused: Vec<String> = self
                        .denials
                        .iter()
                        .filter(|name| *name != ask::TOOL)
                        .cloned()
                        .collect();
                    return Err(Stop {
                        reason: "tool_error",
                        message: tool_failure_message(
                            &self.failed,
                            &refused,
                            self.replied_before_failure,
                        ),
                    });
                }
                if self.provider.nudge
                    && !self.definitions.is_empty()
                    && announces_action(&completion.text)
                {
                    let incomplete = |message: String| Stop {
                        reason: "incomplete_action",
                        message,
                    };
                    if nudges >= MAX_NUDGES {
                        return Err(incomplete(format!(
                            "Stopped after {MAX_NUDGES} announcement nudges without a verified final answer. Earlier operations may have taken effect; inspect their state and continue only the remaining work."
                        )));
                    }
                    if calls_at_nudge == Some(self.seen.len()) {
                        return Err(incomplete("The model announced another action without tool progress after a nudge. The task is incomplete; earlier operations may have taken effect. Inspect their state before continuing.".into()));
                    }
                    nudges += 1;
                    calls_at_nudge = Some(self.seen.len());
                    self.push_reply(&completion, json!(completion.text), &[]);
                    self.messages
                        .push(json!({"role": "user", "content": NUDGE}));
                    continue;
                }
                self.push_reply(&completion, json!(reply), &[]);
                if !controls.asides.is_empty() {
                    continue;
                }
                return Ok(());
            }
            if self.definitions.is_empty() {
                return Err(stop(
                    "provider returned tool calls, but no tools are available for this turn",
                ));
            }
            for call in &completion.tool_calls {
                if !self.seen.insert(call.id.clone()) {
                    return Err(stop(
                        "provider reused a tool-call ID; refusing to repeat an operation",
                    ));
                }
            }
            if self.seen.len() > max_calls {
                return Err(stop(format!(
                    "Stopped after {max_calls} tool calls without a final answer. The steps so far already ran, so ask only for what's left."
                )));
            }
            let content = if completion.text.is_empty() {
                Value::Null
            } else {
                json!(completion.text)
            };
            self.push_reply(&completion, content, &replayable(&completion.tool_calls));
            // A failure stays pending only until the bot runs tools again; a person's no stays.
            if self.denials.is_empty() {
                self.tool_failed = false;
                self.failed.clear();
                self.replied_before_failure = false;
                self.refused_after_reply = false;
                self.unrefused = 0;
            }
            if replied && self.tool_failed {
                self.refused_after_reply = false;
            }
            for call in &completion.tool_calls {
                self.call(controls, call, replied).await?;
            }
        }
        Ok(())
    }

    fn push_reply(&mut self, completion: &Completion, content: Value, calls: &[Value]) {
        let mut message = Map::new();
        message.insert("role".into(), json!("assistant"));
        message.insert("content".into(), content);
        let echo = !completion.protocol_reasoning.is_empty()
            && !locked(&self.shared.learned)
                .no_reasoning_replay
                .contains(&self.model);
        if echo {
            message.insert(
                self.provider.replay_field.into(),
                json!(completion.protocol_reasoning),
            );
        }
        if !completion.details.is_empty() {
            message.insert("reasoning_details".into(), json!(completion.details));
        }
        if !calls.is_empty() {
            message.insert("tool_calls".into(), json!(calls));
        }
        if !completion.output.is_empty() {
            self.outputs
                .insert(self.messages.len(), completion.output.clone());
        }
        self.messages.push(Value::Object(message));
    }

    /// One model call, resent as Node resends it.
    async fn request(
        &mut self,
        controls: &mut Controls,
        round: usize,
        carried: &[String; 2],
    ) -> Result<(Completion, Streamed), Stop> {
        let mut attempt = 0;
        loop {
            let mut streamed = Streamed {
                held: carried.clone(),
                ..Streamed::default()
            };
            let fault = match controls
                .run(self.complete(&mut streamed))
                .await
                .ok_or_else(interrupted)?
            {
                Ok(completion) => return Ok((completion, streamed)),
                Err(fault) => fault,
            };
            let openai = is_openai_address(&self.provider.url);
            let verdict = if openai && fault.status == Some(409) {
                Verdict {
                    transient: true,
                    reason: "server_error",
                }
            } else {
                classify(&fault.message, None)
            };
            match &fault.kind {
                // A rejected reasoning echo executed nothing, so the stripped resend repeats nothing.
                Kind::ReasoningReplay if !streamed.any => {
                    locked(&self.shared.learned)
                        .no_reasoning_replay
                        .insert(self.model.clone());
                    for message in &mut self.messages {
                        if let Some(message) = message.as_object_mut() {
                            message.shift_remove("reasoning_content");
                        }
                    }
                    continue;
                }
                // Node resends a trimmed copy first; this driver does not trim.
                Kind::TooLarge => {
                    return Err(stop(format!(
                        "This message is too large for {}. Start a new chat or pick a model that accepts more.",
                        self.model
                    )));
                }
                Kind::RejectedToolCall(_) => {
                    if !streamed.answer && attempt < MAX_ATTEMPTS - 1 {
                        attempt += 1;
                        self.emitter
                            .emit(json!({"type": "turn.retrying", "attempt": attempt,
                            "delayMs": 0, "reason": "tool_use_failed"}));
                        continue;
                    }
                    return Err(stop(refused_call_failure(&fault, !self.seen.is_empty())));
                }
                Kind::ToolsUnsupported
                    if round == 0
                        && self.definitions == [ask::definition()]
                        && !streamed.any
                        && self.seen.is_empty()
                        && verdict.reason == "invalid_request" =>
                {
                    self.definitions.clear();
                    continue;
                }
                _ => {}
            }
            let truncated = fault.kind == Kind::Truncated;
            let scale = if truncated {
                Some(self.provider.retry_scale.unwrap_or(1.0))
            } else {
                self.provider.retry_scale
            };
            let cut = verdict.reason == "stream_cut";
            let Some(scale) = scale.filter(|_| {
                !streamed.any
                    && (truncated || ((!fault.is_protocol() || cut) && verdict.transient))
                    && (cut || self.seen.is_empty())
                    && attempt < MAX_ATTEMPTS - 1
            }) else {
                return Err(fault.into());
            };
            let delay = backoff(attempt);
            attempt += 1;
            let reason = if truncated {
                "stream_truncated"
            } else {
                verdict.reason
            };
            self.emitter.emit(
                json!({"type": "turn.retrying", "attempt": attempt, "delayMs": delay, "reason": reason}),
            );
            let wait = Duration::from_millis((delay as f64 * scale) as u64);
            controls
                .run(tokio::time::sleep(wait))
                .await
                .ok_or_else(interrupted)?;
        }
    }

    /// Moves between the routes a provider refuses, then gives the reply.
    async fn complete(&self, streamed: &mut Streamed) -> Result<Completion, Fault> {
        loop {
            let (route, summaries) = {
                let learned = locked(&self.shared.learned);
                let tools = !self.definitions.is_empty();
                let route = learned.routes.get(&self.model).copied();
                (
                    route.filter(|_| tools).unwrap_or(Route::Chat),
                    tools && !learned.no_summaries.contains(&self.model),
                )
            };
            let before = streamed.any;
            let fault = match self.exchange(route, summaries, streamed).await {
                Err(fault) => fault,
                done => return done,
            };
            let Kind::Route(refusal) = &fault.kind else {
                return Err(fault);
            };
            if streamed.any != before {
                return Err(fault);
            }
            let mut learned = locked(&self.shared.learned);
            let next = match (route, refusal) {
                (Route::Chat, Refusal::ToolsNeedResponses) => {
                    Some(if is_openai_address(&self.provider.url) {
                        Route::Responses
                    } else {
                        Route::ReasoningOff
                    })
                }
                (Route::Responses, Refusal::ResponsesUnavailable) => Some(Route::ReasoningOff),
                (Route::Responses, Refusal::SummariesRefused) if summaries => {
                    learned.no_summaries.insert(self.model.clone());
                    Some(Route::Responses)
                }
                _ => None,
            };
            let Some(next) = next else {
                return Err(Fault::new(
                    Kind::Http,
                    format!(
                        "This model can only use tools through OpenAI's Responses API, and this API address or key can't reach it. Choose another model. Provider: {}",
                        slice_utf16(&fault.message, 300)
                    ),
                ));
            };
            learned.routes.insert(self.model.clone(), next);
        }
    }

    /// One HTTP exchange, with the idle limit on every wait.
    async fn exchange(
        &self,
        route: Route,
        summaries: bool,
        streamed: &mut Streamed,
    ) -> Result<Completion, Fault> {
        let provider = &self.provider;
        let variant = self.turn.variant.as_deref();
        let body = if route == Route::Responses {
            responses_request(
                &self.model,
                &self.messages,
                &self.outputs,
                &self.definitions,
                summaries,
            )
        } else {
            let mut body =
                provider.body(&self.model, &self.messages, variant, &self.turn.thread_id);
            if route == Route::ReasoningOff {
                if variant.is_some_and(|effort| effort != "none") {
                    return Err(Fault::protocol(
                        "This endpoint requires disabling reasoning to use tools. Your selected effort was not changed; use the provider default or choose another endpoint.",
                    ));
                }
                provider.reasoning_off(&self.model, &mut body);
            }
            if !self.definitions.is_empty() {
                body.insert("tools".into(), json!(self.definitions));
            }
            body
        };
        let path = if route == Route::Responses {
            "responses"
        } else {
            "chat/completions"
        };
        let idle = || Fault::new(Kind::Transport, "Streaming idle timeout elapsed");
        let broken = || Fault::new(Kind::Transport, "terminated");
        let payload = Value::Object(body).to_string().into_bytes();
        let url = format!("{}/{path}", provider.url);
        let mut response = tokio::time::timeout(
            provider.idle,
            http::send(&url, hyper::Method::POST, Some(&provider.key), payload),
        )
        .await
        .map_err(|_| idle())?
        .map_err(|()| Fault::new(Kind::Transport, FAILED))?;

        let replayed = self
            .messages
            .iter()
            .any(|message| message.get("reasoning_content").is_some());
        let label = provider.label;
        let tools = !self.definitions.is_empty();
        let refused = |status: u16, body: &str| -> Fault {
            if let Some(words) = provider.plain_refusal(status, body) {
                return Fault {
                    kind: Kind::Http,
                    status: Some(status),
                    message: words.to_owned(),
                };
            }
            let mut fault = http_fault(label, status, body, replayed);
            let off = route == Route::ReasoningOff;
            if let Some(refusal) =
                route_refusal(route == Route::Responses, off, status, body).filter(|_| tools)
            {
                fault.kind = Kind::Route(refusal);
            }
            fault
        };
        let ok = (200..300).contains(&response.status);
        if !ok || (response.json && route != Route::Responses) {
            let limit = if ok { JSON_BODY } else { ERROR_BODY };
            let mut all = Vec::new();
            loop {
                let chunk = tokio::time::timeout(provider.idle, response.chunk())
                    .await
                    .map_err(|_| idle())?;
                match chunk {
                    Ok(Some(chunk)) => all.extend_from_slice(&chunk),
                    Ok(None) => break,
                    Err(()) if ok => return Err(broken()),
                    Err(()) => break,
                }
                if all.len() > limit {
                    if ok {
                        return Err(Fault::protocol("provider response exceeded the size limit"));
                    }
                    all.truncate(limit);
                    break;
                }
            }
            let text = String::from_utf8_lossy(&all);
            if !ok {
                return Err(refused(response.status, &text));
            }
            let completion = whole(&text, self.reading())?;
            let mut on = self.deltas(streamed);
            for (part, reasoning) in [(&completion.reasoning, true), (&completion.text, false)] {
                if !part.is_empty() {
                    on(part, reasoning);
                }
            }
            return Ok(completion);
        }
        let mut chat = ChatStream::new(self.reading());
        let mut responses = ResponsesStream::new(self.reading());
        let mut on = self.deltas(streamed);
        loop {
            let chunk = tokio::time::timeout(provider.idle, response.chunk())
                .await
                .map_err(|_| idle())?
                .map_err(|()| broken())?;
            let done = match (&chunk, route) {
                (Some(chunk), Route::Responses) => responses.push(chunk, &mut on, &refused)?,
                (Some(chunk), _) => chat.push(chunk, &mut on, &refused)?,
                (None, Route::Responses) => {
                    responses.end(&mut on, &refused)?;
                    true
                }
                (None, _) => {
                    chat.end(&mut on, &refused)?;
                    true
                }
            };
            if done {
                break;
            }
        }
        if route == Route::Responses {
            responses.finish()
        } else {
            chat.finish(provider.local)
        }
    }

    fn reading(&self) -> Reading {
        Reading {
            reasoning: self.provider.reasoning,
            chunked_content: self.provider.engine == Engine::Mistral,
        }
    }

    fn deltas<'s>(&'s self, streamed: &'s mut Streamed) -> impl FnMut(&str, bool) + Send + 's {
        move |text, reasoning| {
            streamed.any = true;
            streamed.answer |= !reasoning;
            let (at, kind) = if reasoning {
                (1, "reasoning_text")
            } else {
                (0, "assistant_text")
            };
            delta(
                &self.emitter,
                &self.secrets,
                &mut streamed.held[at],
                text,
                kind,
                false,
            );
        }
    }

    fn preview(&self, value: &Value) -> Option<String> {
        fn scrub(value: &Value, secrets: &Secrets) -> Value {
            match value {
                Value::String(text) => json!(secrets.safe(text)),
                Value::Array(items) => items.iter().map(|item| scrub(item, secrets)).collect(),
                Value::Object(map) => Value::Object(
                    map.iter()
                        .map(|(key, value)| (key.clone(), scrub(value, secrets)))
                        .collect(),
                ),
                other => other.clone(),
            }
        }
        tool_detail_preview(Some(&scrub(value, &self.secrets)))
    }

    fn started(&self, id: &str, title: &str, input: Option<&str>) {
        let mut event = json!({"type": "item.started", "itemType": "tool",
            "itemId": self.secrets.safe(id), "title": self.secrets.safe(title)});
        if let Some(input) = input.filter(|input| !input.is_empty()) {
            event["input"] = json!(input);
        }
        self.emitter.emit(event);
    }

    /// One tool call: its card when it asks, the call, and the result the model reads.
    async fn call(
        &mut self,
        controls: &mut Controls,
        call: &ToolCall,
        replied: bool,
    ) -> Result<(), Stop> {
        if controls.stopped {
            return Err(interrupted());
        }
        let name = call.name.as_str();
        let mut title = name.to_owned();
        let mut counted = true;
        let mut gate_refused = false;
        let mut started = false;
        let mut fatal = None;
        let safe = |text: &str| self.secrets.safe(text);
        let (ok, text) = match tool_arguments(&call.arguments, &safe) {
            Err(fault) => (
                false,
                slice_utf16(&self.secrets.safe(&fault.message), 2_000),
            ),
            Ok(args) if name == ask::TOOL => {
                let args_value = Value::Object(args.clone());
                self.started(&call.id, name, self.preview(&args_value).as_deref());
                started = true;
                match ask::parse(&args, &safe) {
                    None => {
                        self.denials.push(ask::TOOL.into());
                        (false, MALFORMED_QUESTION.to_owned())
                    }
                    Some(questions) => (true, self.question(controls, questions).await),
                }
            }
            Ok(args) => {
                let args = Value::Object(args);
                let refused = self
                    .repeats
                    .as_mut()
                    .and_then(|repeats| repeats.refuses(name, &call.arguments));
                if let Some(refused) = refused {
                    counted = false;
                    (false, self.secrets.safe(&refused))
                } else if let Some(view) = self.session.view(name) {
                    title = view.title.clone();
                    let preview = self.preview(&args);
                    let answer = if view.ask {
                        self.permission(controls, &view.permission_tool, preview.as_deref())
                            .await
                    } else {
                        Answered::Allowed
                    };
                    self.started(&call.id, &title, preview.as_deref());
                    started = true;
                    match answer {
                        Answered::Allowed if !controls.stopped => {
                            let computer_use = self.provider.computer_use;
                            let run = self
                                .session
                                .execute(name, &args, computer_use, CALL_TIMEOUT);
                            match controls.run(run).await {
                                Some(Ok(outcome)) => (outcome.ok, outcome.text),
                                Some(Err(reason)) => {
                                    let text = slice_utf16(&self.secrets.safe(&reason), 2_000);
                                    fatal = Some(text.clone());
                                    (false, text)
                                }
                                None => (false, INTERRUPTED_TOOL.to_owned()),
                            }
                        }
                        other => {
                            self.denials.push(title.clone());
                            gate_refused = matches!(other, Answered::Denied("user"));
                            (false, REFUSED.to_owned())
                        }
                    }
                } else {
                    (
                        false,
                        "The requested tool was not advertised for this turn".to_owned(),
                    )
                }
            }
        };
        if !started {
            self.started(&call.id, name, None);
        }
        let note = self
            .repeats
            .as_mut()
            .filter(|_| counted)
            .and_then(|repeats| repeats.note(name, &call.arguments, ok, &text));
        let text = self.secrets.safe(&text);
        let output = self.preview(&json!({"ok": ok, "result": text}));
        let mut event = json!({"type": "item.completed", "itemType": "tool",
                "itemId": self.secrets.safe(&call.id), "ok": ok});
        if let Some(output) = output {
            event["output"] = json!(output);
        }
        self.emitter.emit(event);
        if !ok {
            self.tool_failed = true;
            self.failed.push(title);
            self.replied_before_failure |= replied;
            if gate_refused {
                self.refused_after_reply |= replied;
            } else {
                self.unrefused += 1;
            }
        }
        let result = match note {
            Some(note) => format!("{text}\n\n{note}"),
            None => text,
        };
        self.messages
            .push(json!({"role": "tool", "tool_call_id": call.id,
            "content": json!({"ok": ok, "result": result}).to_string()}));
        if controls.stopped {
            return Err(interrupted());
        }
        if let Some(fatal) = fatal {
            return Err(stop(fatal));
        }
        match self
            .repeats
            .as_ref()
            .and_then(|repeats| repeats.stopped.clone())
        {
            Some(message) => Err(Stop {
                reason: "incomplete_action",
                message,
            }),
            None => Ok(()),
        }
    }

    async fn permission(
        &self,
        controls: &mut Controls,
        tool: &str,
        input: Option<&str>,
    ) -> Answered {
        if controls.stopped {
            return Answered::Denied("system");
        }
        let id = uuid::Uuid::new_v4().to_string();
        let summary = input.unwrap_or("This tool has no arguments.");
        self.emitter.emit(
            json!({"type": "request.opened", "requestType": "permission", "requestId": id,
            "tool": tool, "summary": summary, "allowSession": false}),
        );
        let answer = controls.card(&id, false).await;
        let (behavior, source) = match &answer {
            Answered::Allowed => ("allow", "user"),
            Answered::Denied(source) => ("deny", *source),
            Answered::Said(_) => ("deny", "system"),
        };
        self.emitter
            .emit(json!({"type": "request.resolved", "requestId": id,
            "behavior": behavior, "source": source}));
        answer
    }

    async fn question(&self, controls: &mut Controls, questions: Vec<Value>) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let mut event = json!({"type": "request.opened", "requestType": "question", "requestId": id,
            "tool": ask::TOOL, "summary": ask::summary(&questions), "questions": questions});
        if let Some(choices) = ask::choices(&questions) {
            event["choices"] = json!(choices);
        }
        if controls.stopped {
            return UNANSWERED.into();
        }
        self.emitter.emit(event);
        let answer = controls.card(&id, true).await;
        let (behavior, source) = match &answer {
            Answered::Said(_) => ("answer", "user"),
            Answered::Denied(source) => ("deny", *source),
            Answered::Allowed => ("deny", "system"),
        };
        self.emitter
            .emit(json!({"type": "request.resolved", "requestId": id,
            "behavior": behavior, "source": source}));
        match answer {
            Answered::Said(message) => message,
            _ => UNANSWERED.into(),
        }
    }
}

/// A count as JavaScript writes it: without a fraction when it has none.
fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9e15 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

fn usage_value(usage: &Usage) -> Value {
    let mut value = json!({"input": number(usage.input), "output": number(usage.output)});
    if let Some(cached) = usage.cached_input {
        value["cachedInput"] = number(cached);
    }
    value
}

/// `toolFailureMessage`.
fn tool_failure_message(failed: &[String], refused: &[String], replied_first: bool) -> String {
    fn unique(names: &[String]) -> Vec<&String> {
        let mut seen = HashSet::new();
        names.iter().filter(|name| seen.insert(*name)).collect()
    }
    fn quoted(name: &str) -> String {
        if utf16_len(name) > 80 {
            format!("“{}…”", slice_utf16(name, 79))
        } else {
            format!("“{name}”")
        }
    }
    fn list(names: &[&String]) -> String {
        let shown: Vec<String> = names.iter().take(3).map(|name| quoted(name)).collect();
        let more = names.len() - shown.len();
        if more > 0 {
            return format!("{} and {more} more", shown.join(", "));
        }
        match shown.split_last() {
            Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
            _ => shown.concat(),
        }
    }
    let not_allowed = unique(refused);
    let broke: Vec<&String> = unique(failed)
        .into_iter()
        .filter(|name| !not_allowed.contains(name))
        .collect();
    let calls = |names: &[&String]| {
        let what = if names.len() == 1 {
            "the tool call"
        } else {
            "the tool calls"
        };
        format!("{what} {}", list(names))
    };
    let wasnt = if not_allowed.len() == 1 {
        "wasn't allowed"
    } else {
        "weren't allowed"
    };
    let why = match (broke.is_empty(), not_allowed.is_empty()) {
        (false, false) => format!(
            "{} failed and {} {wasnt}",
            calls(&broke),
            list(&not_allowed)
        ),
        (false, true) => format!("{} failed", calls(&broke)),
        (true, false) => format!("{} {wasnt}", calls(&not_allowed)),
        (true, true) => "a tool call failed".into(),
    };
    let after = if !broke.is_empty() || not_allowed.is_empty() {
        "the failed step shows the error"
    } else {
        "that step didn't run"
    };
    let reply = if replied_first {
        "The reply was already delivered"
    } else {
        "The bot's reply isn't proof the work was done"
    };
    format!("Stopped because {why}. {reply}; {after}.")
}
