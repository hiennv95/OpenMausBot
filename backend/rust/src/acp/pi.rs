//! One Pi turn as a state machine: Pi's own `--mode rpc` protocol, newline JSON keyed by `type`. Pinned Node:
//! `server/drivers/pi.ts`.

use super::core::Out;
use super::preview::{command_summary, redact_text, tool_detail_preview};
use super::run::Machine;
use super::spec::{BASE, McpFile, Spec};
use super::text::slice_utf16;
use super::{Decision, Respond, Turn};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
};

const SLOW_MS: u64 = 20_000;
const PROMPT_MS: u64 = 120_000;
const AGENT_END_MS: u64 = 60_000;
const ASK_MS: u64 = 15 * 60_000;
const CHUNK_TOTAL_MAX: usize = 64 * 1024 * 1024;
const MAX_ASKS: usize = 256;
const QUESTION_MAX: usize = 8_000;

pub(super) const SPEC: Spec = Spec {
    kind: "pi",
    name: "pi",
    cli: "pi",
    // Pi's own shell and edit tools never ask.
    asks: false,
    env: |env, host, _| {
        let data = &host.data_dir;
        crate::engine::pi_catalog::use_own_agent_dir(env, data, &host.instance_id);
        None
    },
    mcp_file: McpFile::Env("OMB_MCP_CONFIG"),
    ..BASE
};

/// A conversation's session folder, which only its own turns name.
pub(super) fn session_dir(data: &Path, instance: &str, turn: &Turn) -> PathBuf {
    use sha2::{Digest, Sha256};
    let key = json!([instance, turn.bot_id, turn.thread_id]).to_string();
    let digest: String = Sha256::digest(key.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    data.join("pi-sessions").join("local").join(digest)
}

/// Security: a cursor resumes only a file directly in this conversation's folder, never a link.
pub(super) fn session_path(dir: &Path, cursor: Option<&str>) -> Option<PathBuf> {
    let path = PathBuf::from(cursor?);
    let inside = path.parent() == Some(dir) && path.file_name().is_some();
    (inside && path.symlink_metadata().is_ok_and(|meta| meta.is_file())).then_some(path)
}

pub(super) fn model_of(turn: &Turn) -> Option<(&str, &str)> {
    let (provider, model) = turn.model.as_deref()?.split_once('/')?;
    (!provider.is_empty() && !model.is_empty()).then_some((provider, model))
}

pub(super) fn args(
    dir: &Path,
    session: Option<&Path>,
    turn: &Turn,
    extension: &Path,
) -> Vec<String> {
    let text = |path: &Path| path.to_string_lossy().into_owned();
    let mut args = vec![
        "--mode".to_owned(),
        "rpc".to_owned(),
        "--session-dir".to_owned(),
        text(dir),
    ];
    if let Some(session) = session {
        args.extend(["--session".to_owned(), text(session)]);
    }
    if let Some((provider, model)) = model_of(turn) {
        args.extend(["--provider", provider, "--model", model].map(str::to_owned));
    }
    if let Some(effort) = turn.effort.as_deref() {
        let level = match effort {
            "none" => "off",
            "ultra" | "persistent" => "max",
            other => other,
        };
        args.extend(["--thinking".to_owned(), level.to_owned()]);
    }
    args.extend(["-e".to_owned(), text(extension)]);
    args
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Opening,
    Prompting,
    Done,
}

struct Ask {
    id: String,
    method: Method,
    options: Vec<String>,
    deadline: Option<u64>,
}

#[derive(Clone, Copy, PartialEq)]
enum Method {
    Select,
    Confirm,
    Input,
}

struct Chunks {
    id: String,
    count: u64,
    next: u64,
    text: String,
}

pub(super) struct Pi {
    turn: Turn,
    /// The session this launch resumed.
    session: Option<PathBuf>,
    phase: Phase,
    now: u64,
    deadline: Option<u64>,
    grace: Option<u64>,
    slow: bool,
    accepted: bool,
    answered: bool,
    stopped: bool,
    ran: Option<(String, String)>,
    text: String,
    asks: VecDeque<Ask>,
    chunks: Option<Chunks>,
    usage: Option<(u64, u64, Option<u64>)>,
    cost: f64,
    counted: bool,
    out: Vec<Out>,
}

fn count(value: &Value) -> Option<u64> {
    value.as_u64()
}

impl Pi {
    pub fn new(turn: Turn, session: Option<PathBuf>) -> Self {
        Self {
            turn,
            session,
            phase: Phase::Opening,
            now: 0,
            deadline: None,
            grace: None,
            slow: false,
            accepted: false,
            answered: false,
            stopped: false,
            ran: None,
            text: String::new(),
            asks: VecDeque::new(),
            chunks: None,
            usage: None,
            cost: 0.0,
            counted: false,
            out: Vec::new(),
        }
    }

    fn emit(&mut self, event: Value) {
        self.out.push(Out::Event(event));
    }

    fn send(&mut self, frame: Value) {
        self.out.push(Out::Send(frame));
    }

    fn flush(&mut self) {
        let text = std::mem::take(&mut self.text);
        if !text.trim().is_empty() {
            self.emit(
                json!({"type": "item.completed", "itemType": "assistant_text", "text": text}),
            );
        }
    }

    fn finish(&mut self, ok: bool, reason: &str, error: Option<Value>) {
        if self.phase == Phase::Done {
            return;
        }
        for ask in std::mem::take(&mut self.asks) {
            self.send(json!({"type": "extension_ui_response", "id": ask.id, "cancelled": true}));
        }
        self.flush();
        if let Some(mut error) = error {
            error["type"] = json!("runtime.error");
            self.emit(error);
        }
        let mut done = json!({"type": "turn.completed", "ok": ok, "stopReason": reason});
        if let Some((input, output, cached)) = self.usage {
            done["usage"] = json!({"input": input, "output": output});
            if let Some(cached) = cached {
                done["usage"]["cachedInput"] = json!(cached);
            }
        }
        if self.cost > 0.0 {
            done["cost"] = json!(self.cost);
        }
        self.emit(done);
        self.phase = Phase::Done;
        self.out.push(Out::Finished);
    }

    fn fail(&mut self, message: &str) {
        let message = slice_utf16(&redact_text(message), 2_000);
        self.finish(false, "failed", Some(json!({"message": message})));
    }

    fn run_over(&mut self) {
        let (reason, error) = self.ran.take().unwrap_or_default();
        match reason.as_str() {
            "error" | "failed" => {
                let error = if error.is_empty() {
                    "pi turn failed"
                } else {
                    &error
                };
                self.fail(&error.to_owned());
            }
            "cancelled" | "aborted" => self.finish(true, "cancelled", None),
            _ => self.finish(true, "end_turn", None),
        }
    }

    /// Pi reports a model call's usage on its message_end and again on turn_end.
    fn add_usage(&mut self, usage: &Value) {
        if !usage.is_object() || self.counted {
            return;
        }
        self.counted = true;
        let read = count(&usage["cacheRead"]);
        let (input, output, cached) = self.usage.unwrap_or((0, 0, None));
        let cached = read.map_or(cached, |read| {
            Some(cached.unwrap_or(0).saturating_add(read))
        });
        let input = [&usage["input"], &usage["cacheRead"], &usage["cacheWrite"]]
            .into_iter()
            .filter_map(count)
            .fold(input, u64::saturating_add);
        let output = output.saturating_add(count(&usage["output"]).unwrap_or(0));
        self.usage = Some((input, output, cached));
        self.cost += usage["cost"]["total"]
            .as_f64()
            .filter(|cost| *cost > 0.0)
            .unwrap_or(0.0);
    }

    fn opened(&mut self, state: &Value) {
        let file = state["sessionFile"]
            .as_str()
            .filter(|file| !file.is_empty());
        let id = file.or_else(|| state["sessionId"].as_str());
        let model = &state["model"];
        let model = match (model["provider"].as_str(), model["id"].as_str()) {
            (Some(provider), Some(id)) if !provider.is_empty() && !id.is_empty() => {
                Some(format!("{provider}/{id}"))
            }
            _ => None,
        };
        if let Some(session) = &self.session
            && file.map(Path::new) != Some(session.as_path())
        {
            return self.fail("pi did not open the conversation's session");
        }
        if let Some((provider, chosen)) = model_of(&self.turn)
            && model.as_deref() != Some(&format!("{provider}/{chosen}"))
        {
            let error = json!({"message": "Pi did not confirm the selected model", "text": {"key": "chat.notice.piModelNotConfirmed"}});
            return self.finish(false, "failed", Some(error));
        }
        self.emit(json!({"type": "session.started", "sessionId": id, "model": model}));
        let recovered = self
            .turn
            .recovery_text
            .as_deref()
            .filter(|_| self.session.is_none() && self.turn.resume_cursor.is_some());
        let text = recovered.unwrap_or(&self.turn.text);
        let message = match self.turn.system.as_deref() {
            Some(system) if !system.is_empty() => format!("{system}\n\n{text}"),
            _ => text.to_owned(),
        };
        self.phase = Phase::Prompting;
        self.deadline = Some(self.now.saturating_add(PROMPT_MS));
        self.send(json!({"type": "prompt", "id": "prompt", "message": message}));
    }

    fn response(&mut self, frame: &Value) {
        let success = frame["success"] == true;
        let why = frame["error"].as_str().unwrap_or("pi refused the request");
        match (frame["id"].as_str(), self.phase) {
            (Some("get_state"), Phase::Opening) if success => {
                self.deadline = None;
                self.opened(&frame["data"]);
            }
            (Some("get_state"), Phase::Opening) => self.fail(why),
            (Some("prompt"), Phase::Prompting) if success => {
                self.accepted = true;
                self.answered = true;
                self.deadline = None;
            }
            (Some("prompt"), Phase::Prompting) if !self.accepted => self.fail(why),
            _ => {}
        }
    }

    fn ask(&mut self, frame: &Value) {
        let method = match frame["method"].as_str() {
            Some("select") => Method::Select,
            Some("confirm") => Method::Confirm,
            Some("input") => Method::Input,
            _ => return,
        };
        let Some(id) = frame["id"].as_str().map(str::to_owned) else {
            return;
        };
        if self.phase != Phase::Prompting || self.stopped || self.asks.len() >= MAX_ASKS {
            return self
                .send(json!({"type": "extension_ui_response", "id": id, "cancelled": true}));
        }
        self.flush();
        let question = method != Method::Confirm;
        let fallback = if question {
            "pi has a question"
        } else {
            "pi wants confirmation"
        };
        let title = frame["title"].as_str();
        let summary = slice_utf16(
            &redact_text(title.unwrap_or(fallback)),
            if question { QUESTION_MAX } else { 200 },
        );
        let options: Vec<String> = frame["options"]
            .as_array()
            .filter(|_| method == Method::Select)
            .into_iter()
            .flatten()
            .filter_map(|option| option.as_str().map(str::to_owned))
            .collect();
        let mut event = json!({"type": "request.opened", "requestId": id,
            "requestType": if question { "question" } else { "permission" },
            "tool": redact_text(title.unwrap_or("pi")), "summary": summary});
        if !options.is_empty() {
            event["choices"] = json!(options);
        }
        self.asks.push_back(Ask {
            id,
            method,
            options,
            deadline: (!question).then(|| self.now.saturating_add(ASK_MS)),
        });
        self.emit(event);
    }

    fn frame(&mut self, frame: &Value) {
        match frame["type"].as_str().unwrap_or_default() {
            "response" => self.response(frame),
            "extension_ui_request" => self.ask(frame),
            "rpc_chunk" => self.chunk(frame),
            _ if self.phase != Phase::Prompting => {}
            "message_update" => {
                let event = &frame["assistantMessageEvent"];
                let Some(delta) = event["delta"].as_str() else {
                    return;
                };
                let kind = match event["type"].as_str() {
                    Some("text_delta") => "assistant_text",
                    Some("thinking_delta") => "reasoning_text",
                    _ => return,
                };
                if kind == "assistant_text" {
                    self.text.push_str(delta);
                }
                self.emit(json!({"type": "content.delta", "streamKind": kind, "delta": delta}));
            }
            "tool_execution_start" => {
                self.flush();
                let args = &frame["args"];
                let name = frame["toolName"].as_str().unwrap_or("tool");
                let title = args["name"]
                    .as_str()
                    .filter(|target| name == "mcp_call_tool" && !target.is_empty())
                    .unwrap_or(name);
                let mut event = json!({"type": "item.started", "itemType": "tool",
                    "itemId": frame["toolCallId"], "title": slice_utf16(&redact_text(title), 80)});
                if let Some(command) = args["command"].as_str() {
                    event["summary"] = json!(command_summary(command));
                }
                if let Some(input) = tool_detail_preview((!args.is_null()).then_some(args)) {
                    event["input"] = json!(input);
                }
                self.emit(event);
            }
            "tool_execution_end" => {
                let result = &frame["result"];
                let mut event = json!({"type": "item.completed", "itemType": "tool",
                    "itemId": frame["toolCallId"], "ok": frame["isError"] != true});
                if let Some(output) = tool_detail_preview((!result.is_null()).then_some(result)) {
                    event["output"] = json!(output);
                }
                self.emit(event);
            }
            "message_end" if frame["message"]["role"] == "assistant" => {
                let usage = &frame["message"]["usage"];
                self.add_usage(usage);
                let (input, read, write, output) = (
                    count(&usage["input"]),
                    count(&usage["cacheRead"]),
                    count(&usage["cacheWrite"]),
                    count(&usage["output"]),
                );
                if [input, read, write, output].iter().all(Option::is_none) {
                    return;
                }
                let used = input.unwrap_or(0).saturating_add(read.unwrap_or(0));
                let mut event = json!({"type": "thread.token-usage.updated", "input": used,
                    "output": output.unwrap_or(0),
                    "contextTokens": used.saturating_add(write.unwrap_or(0))});
                if let Some(read) = read {
                    event["cachedInput"] = json!(read);
                }
                self.emit(event);
            }
            "turn_end" if self.answered => {
                self.grace = None;
                let usage = if frame["usage"].is_null() {
                    &frame["message"]["usage"]
                } else {
                    &frame["usage"]
                };
                self.add_usage(usage);
                self.counted = false;
                let reason = frame["message"]["stopReason"].as_str().unwrap_or_default();
                if matches!(reason, "toolUse" | "tool_use" | "tool_calls") {
                    return;
                }
                let error = frame["message"]["errorMessage"]
                    .as_str()
                    .unwrap_or_default();
                self.ran = Some((reason.to_owned(), error.to_owned()));
                self.grace = Some(self.now.saturating_add(AGENT_END_MS));
            }
            "turn_start" | "agent_start" | "compaction_start" | "auto_compaction_start" => {
                self.grace = None;
            }
            "agent_end" => {
                self.grace = None;
                if frame["isTerminal"] != false && frame["willRetry"] != true && self.answered {
                    self.run_over();
                }
            }
            "prompt_result" if frame["agentInvoked"] == false && self.answered => {
                let reason = frame["status"].as_str().unwrap_or_default();
                let error = frame["error"]["message"].as_str().unwrap_or_default();
                self.ran = Some((reason.to_owned(), error.to_owned()));
                self.run_over();
            }
            "agent_settled" if self.answered => self.run_over(),
            _ => {}
        }
    }

    /// A frame too long for one line arrives in numbered pieces.
    fn chunk(&mut self, frame: &Value) {
        let (Some(id), Some(data), Some(index), Some(total)) = (
            frame["id"].as_str(),
            frame["data"].as_str(),
            count(&frame["index"]),
            count(&frame["count"]),
        ) else {
            return;
        };
        if index == 0 && (2..=256).contains(&total) {
            self.chunks = Some(Chunks {
                id: id.to_owned(),
                count: total,
                next: 0,
                text: String::new(),
            });
        }
        let Some(chunks) = &mut self.chunks else {
            return;
        };
        if chunks.id != id
            || chunks.next != index
            || chunks.count != total
            || chunks.text.len().saturating_add(data.len()) > CHUNK_TOTAL_MAX
        {
            self.chunks = None;
            return;
        }
        chunks.text.push_str(data);
        chunks.next += 1;
        if chunks.next < chunks.count {
            return;
        }
        let text = std::mem::take(&mut chunks.text);
        self.chunks = None;
        if let Ok(whole) = crate::json_input::from_str::<Value>(&text)
            && whole["type"] != "rpc_chunk"
        {
            self.frame(&whole);
        }
    }
}

impl Machine for Pi {
    fn start(&mut self, now: u64) {
        self.now = now;
        self.emit(json!({"type": "turn.started"}));
        self.send(json!({"id": "negotiate", "type": "negotiate_protocol", "protocolVersion": 2}));
        self.send(json!({"type": "get_state", "id": "get_state"}));
        self.deadline = Some(now.saturating_add(SLOW_MS));
    }

    fn message(&mut self, message: Value, now: u64) {
        self.now = now;
        if self.phase != Phase::Done {
            self.frame(&message);
        }
    }

    fn tick(&mut self, now: u64) {
        self.now = now;
        while let Some(index) = self
            .asks
            .iter()
            .position(|ask| ask.deadline.is_some_and(|deadline| deadline <= now))
        {
            if let Some(ask) = self.asks.remove(index) {
                self.send(
                    json!({"type": "extension_ui_response", "id": ask.id, "cancelled": true}),
                );
                self.emit(json!({"type": "request.resolved", "requestId": ask.id, "behavior": "deny", "source": "timeout"}));
            }
        }
        if self.grace.is_some_and(|at| at <= now) {
            self.grace = None;
            return self.run_over();
        }
        if self.deadline.is_none_or(|at| at > now) || self.phase == Phase::Done {
            return;
        }
        self.deadline = None;
        if self.stopped {
            self.finish(true, "cancelled", None);
        } else if self.phase == Phase::Prompting {
            self.fail("pi did not accept the prompt in time");
        } else if !self.slow {
            self.slow = true;
            self.emit(json!({"type": "runtime.notice", "message": "Pi is taking longer than usual to start this conversation's session. The turn goes on when Pi answers. Press Stop to cancel it.", "text": {"key": "chat.notice.piSessionSlow"}}));
        }
    }

    fn next_deadline(&self) -> Option<u64> {
        if self.phase == Phase::Done {
            return None;
        }
        self.asks
            .iter()
            .filter_map(|ask| ask.deadline)
            .chain(self.deadline)
            .chain(self.grace)
            .min()
    }

    fn interrupt(&mut self, now: u64) {
        self.now = now;
        if self.phase == Phase::Done || self.stopped {
            return;
        }
        self.stopped = true;
        self.send(json!({"type": "abort"}));
        self.finish(true, "cancelled", None);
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
        let Some(ask) = self.asks.remove(index) else {
            return Respond::Unavailable;
        };
        let cancelled = json!({"type": "extension_ui_response", "id": ask.id, "cancelled": true});
        let question = ask.method != Method::Confirm;
        let (frame, behavior, answered) = match decision {
            Decision::Answer if question => {
                let value = text.unwrap_or_default();
                if ask.method == Method::Select && !ask.options.iter().any(|option| option == value)
                {
                    (cancelled, "deny", Respond::Rejected)
                } else {
                    let frame =
                        json!({"type": "extension_ui_response", "id": ask.id, "value": value});
                    (frame, "answer", Respond::Answered)
                }
            }
            Decision::Allow if !question => (
                json!({"type": "extension_ui_response", "id": ask.id, "confirmed": true}),
                "allow",
                Respond::AllowedOnce,
            ),
            _ => (cancelled, "deny", Respond::Rejected),
        };
        self.send(frame);
        self.emit(json!({"type": "request.resolved", "requestId": ask.id, "behavior": behavior, "source": "user"}));
        answered
    }

    fn exit(&mut self, _how: &str, detail: &str) {
        if self.stopped {
            return self.finish(true, "cancelled", None);
        }
        // Pi's words are the lines of its own that begin with `Error`, when it wrote any.
        let said = detail
            .split(" | ")
            .find_map(|line| line.find("Error:").map(|at| &line[at..]));
        let message = match said {
            Some(said) => format!("pi exited before replying: {said}"),
            None => "pi process exited before replying".to_owned(),
        };
        self.fail(&message);
    }

    fn take(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.out)
    }

    fn finished(&self) -> bool {
        self.phase == Phase::Done
    }
}

/// The MCP servers Pi's extension mounts, with the level its gates read.
pub(super) fn mcp_config(servers: serde_json::Map<String, Value>) -> Value {
    json!({"mcpServers": servers, "approvalMode": "ask", "askUser": true})
}
