use super::{
    RunningTurn,
    control::ActiveTurns,
    floor,
    grants::{self, CommandScope},
    questions,
};
use crate::workspace::{OrderedState, audit, provider_settings};
use omb_backend::{
    engine::claude_stream::EngineControl,
    registry::{Part, read_leased_part},
    settings_status::safety_floor_enabled,
    template_privacy::redact_credentials,
    workspace_lease::WorkspaceLease,
};
use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, SeqAccess, Visitor},
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fmt,
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Notify, mpsc, oneshot};
use uuid::Uuid;

const ASK_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const SUMMARY_MAX: usize = 200;
const QUESTION_MAX: usize = 8_000;
const ASK_USER_QUESTION_TOOL: &str = "AskUserQuestion";
const DENIED: &str = "Denied from OpenMausBot";
const REFUSED_NEXT_STEP: &str = " Tell the person in one line what you did not do, offer the simplest other way (for a file: drag it into the chat or paste its text), and say what you will deliver once you have it.";
const DENY_TIMEOUT_NOTE: &str = "OpenMausBot: nobody answered this permission request in time. Skip this action and finish what you can without it.";
const ASK_SERVER_MANIFEST: &str =
    include_str!("../../engine/claude_invocation/ask_server_manifest.json");
const ACTIVITY_ORDER: [&str; 4] = ["waiting-on-you", "no-signal", "working", "dead"];

pub(in crate::workspace) struct CodexAsk {
    pub(super) row: Value,
    pub(super) votes: oneshot::Receiver<Vote>,
}

pub(super) struct Vote {
    pub(super) allow: bool,
    pub(super) message: Option<String>,
    pub(super) always: bool,
    pub(super) remember: bool,
    /// Allow the same tool until this turn ends.
    pub(super) turn: bool,
    /// The person answered in words.
    pub(super) words: bool,
    pub(super) delivered: oneshot::Sender<bool>,
}

pub(in crate::workspace) enum Asked {
    Answered,
    Stopped,
}

/// The turn's engine input. The stream loop owns the pipe, so an open card never holds up what the engine says next.
#[derive(Clone)]
pub(in crate::workspace) struct EngineReplies(pub(in crate::workspace) mpsc::Sender<EngineReply>);

pub(in crate::workspace) struct EngineReply {
    pub(in crate::workspace) frame: Vec<u8>,
    pub(in crate::workspace) written: oneshot::Sender<io::Result<()>>,
}

impl EngineReplies {
    async fn write_all(&self, frame: &[u8]) -> io::Result<()> {
        let (written, ack) = oneshot::channel();
        let reply = EngineReply {
            frame: frame.to_vec(),
            written,
        };
        self.0
            .send(reply)
            .await
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        ack.await.map_err(|_| io::ErrorKind::BrokenPipe)?
    }
}

enum End {
    Person(Vote),
    TimedOut,
    Ended,
}

pub(in crate::workspace) struct Asks {
    pub(super) turn: Arc<RunningTurn>,
    pub(super) turns: Arc<ActiveTurns>,
    pub(super) audit: Arc<audit::Audit>,
    pub(super) provider: String,
    pub(super) held: Vec<String>,
    /// Where the CLI runs, links resolved: the scope of a saved command.
    pub(super) cwd: Option<String>,
    pub(super) turn_allowed: Mutex<HashSet<String>>,
}

/// What Ask mode makes of one request before anyone is shown it.
struct Judged {
    source: &'static str,
    /// The chip text when the app answers.
    approve: Option<&'static str>,
    /// A never-list block that replaces an automatic allow.
    block: Option<floor::Block>,
    command: Option<CommandScope>,
    tool_key: Option<String>,
    turn_key: Option<String>,
    /// The request widens the engine's sandbox.
    explicit: bool,
}

const HELD_OUTBOUND: &str = "This sends something on your behalf, so it asks you first.";
const HELD_SANDBOX: &str =
    "This loosens the AI's own safety limits, so only Full access can approve it automatically.";
const RULE_NOT_SAVED: &str = "Command allowed once, but its allowlist rule could not be saved. Try again from the permissions menu.";

impl Asks {
    pub(in crate::workspace) fn native(&self, direction: &str, line: &[u8]) {
        let held: Vec<_> = self.held.iter().map(String::as_str).collect();
        self.audit
            .native(&self.turn.target.thread, direction, line, &held);
    }

    pub(in crate::workspace) async fn tool_started(&self, line: &[u8]) -> io::Result<()> {
        let frame: Value = serde_json::from_slice(line)?;
        let tools: Vec<Value> = frame["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| block["type"] == "tool_use")
            .cloned()
            .collect();
        if tools.is_empty() {
            return Ok(());
        }
        let credentials = self.held.clone();
        self.blocking(move |turn, _, _, held| {
            let credentials: Vec<_> = credentials.iter().map(String::as_str).collect();
            for block in tools {
                let mut tool = json!({ "name": block["name"], "input": block["input"], "itemId": block["id"] });
                if let Some(command) = block["input"]["command"].as_str() {
                    tool["summary"] = json!(command);
                }
                let tool: Value = serde_json::from_str(&redact_credentials(&tool.to_string(), &credentials))?;
                let row = turn.conversations.writable.messages.append_turn_row(
                    held, &turn.target, &turn.turn_id, &turn.request_id,
                    json!({ "kind": "activity", "tool": tool }),
                )?;
                let mut state = turn.conversations.app.workspace.state.lock().expect("workspace lock");
                turn.message(&mut state, "message", &row, &row);
            }
            Ok(())
        }).await
    }

    /// A tool answered with an error: its row says so, with what it answered (Claude Code 2.1.x puts that in the
    /// `tool_result` block of the next user frame).
    pub(in crate::workspace) async fn tool_failed(&self, message: &Value) -> io::Result<()> {
        let failed: Vec<(String, String)> = message["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| block["type"] == "tool_result" && block["is_error"] == true)
            .filter_map(|block| {
                let output = match &block["content"] {
                    Value::String(text) => text.clone(),
                    other => serde_json::to_string_pretty(other).ok()?,
                };
                Some((block["tool_use_id"].as_str()?.to_owned(), output))
            })
            .collect();
        if failed.is_empty() {
            return Ok(());
        }
        let credentials = self.held.clone();
        self.blocking(move |turn, _, _, held| {
            let credentials: Vec<_> = credentials.iter().map(String::as_str).collect();
            for (item, output) in failed {
                let output = redact_credentials(&output, &credentials);
                let thread = &turn.target.thread;
                if let Some(row) = turn
                    .conversations
                    .writable
                    .messages
                    .fail_tool(held, thread, &item, &output)?
                {
                    let mut state = turn
                        .conversations
                        .app
                        .workspace
                        .state
                        .lock()
                        .expect("workspace lock");
                    turn.message(&mut state, "message.patch", &row, &row);
                }
            }
            Ok(())
        })
        .await
    }

    /// `shown` is notified once a card waits for the person.
    pub(in crate::workspace) async fn permission<S>(
        &self,
        control_id: &str,
        request: EngineControl,
        line: &[u8],
        engine: &EngineReplies,
        mut stop: Pin<&mut S>,
        shown: &Notify,
    ) -> io::Result<Asked>
    where
        S: Future<Output = ()>,
    {
        if let EngineControl::McpMessage {
            server_name,
            message,
        } = request
        {
            return self
                .mcp(control_id, server_name, message, (engine, stop, shown))
                .await;
        }
        let EngineControl::CanUseTool {
            tool_name: Some(tool),
            input,
            tool_use_id,
            permission_suggestions,
        } = request
        else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Claude permission request without a tool",
            ));
        };
        let input = input.unwrap_or_else(|| json!({}));
        let tool_use_id = tool_use_id.filter(|id| valid_ask_id(id));
        if tool == ASK_USER_QUESTION_TOOL {
            return self
                .native_questions(control_id, tool_use_id, input, (engine, stop, shown))
                .await;
        }
        let request_id = self.free_id(tool_use_id.as_deref());
        let held: Vec<_> = self.held.iter().map(String::as_str).collect();
        let summary = ask_summary(&tool, &input, ordered_input(line).as_ref(), &held);
        let judged = self.judge(&tool, &input, &summary).await?;
        let mut card = json!({
            "title": "Approval needed", "subtitle": summary, "options": ["Allow", "Deny"],
            "requestId": request_id, "requestType": "permission", "tool": tool,
        });
        if !judged.explicit {
            card["allowSession"] = json!(true);
        }
        if let Some(command) = &judged.command {
            card["commandAllowlist"] = json!(command);
        }
        if let Some(key) = &judged.tool_key {
            card["allowKey"] = json!(key);
        }
        if judged.turn_key.is_some() {
            card["allowTurn"] = json!(true);
        }
        let held_note = match judged.source {
            "outbound-guard" => Some((HELD_OUTBOUND, "approval.held.outbound")),
            "explicit-approval-block" => Some((HELD_SANDBOX, "approval.held.sandbox")),
            _ => None,
        };
        if let Some((note, code)) = held_note {
            card["held"] = json!(note);
            card["heldCode"] = json!(code);
        }
        if judged.approve.is_some() {
            return self
                .alone(
                    control_id,
                    tool_use_id.as_deref(),
                    input,
                    card,
                    judged,
                    (engine, stop),
                )
                .await;
        }
        let explicit = judged.explicit;
        let thread = &self.turn.target.thread;
        let rememberable = judged.command.is_some();
        let Some(votes) = self
            .turns
            .open_ask(thread, &request_id, rememberable, (false, false))
        else {
            return Ok(Asked::Stopped);
        };
        let opened = self
            .open(card, &request_id, &tool, &summary, judged.source)
            .await;
        let command = judged.command;
        let turn_key = judged.turn_key;
        let row = match opened {
            Ok(row) => row,
            Err(cause) => {
                self.turns.close_ask(thread, &request_id);
                return Err(cause);
            }
        };
        shown.notify_one();
        let end = tokio::select! {
            biased;
            _ = stop.as_mut() => None,
            _ = tokio::time::sleep(ASK_TIMEOUT) => Some(End::TimedOut),
            vote = votes => Some(vote.map_or(End::Ended, End::Person)),
        };
        let end = match end {
            Some(end) => end,
            None => {
                self.close(row, false, "system", false).await?;
                return Ok(Asked::Stopped);
            }
        };
        let (reply, allow, source) = match &end {
            End::Person(vote) if vote.allow => {
                let mut reply = json!({ "behavior": "allow", "updatedInput": input });
                // A card that needs explicit approval offers no session grant.
                if vote.always
                    && !explicit
                    && let Some(Value::Array(mut rules)) = permission_suggestions
                    && !rules.is_empty()
                {
                    // The CLI may suggest saving a rule to a settings file, which outlasts the session.
                    for rule in &mut rules {
                        if let Some(rule) = rule.as_object_mut() {
                            rule.insert("destination".into(), json!("session"));
                        }
                    }
                    reply["updatedPermissions"] = Value::Array(rules);
                }
                (reply, true, "user")
            }
            End::Person(vote) => {
                let message = vote
                    .message
                    .as_deref()
                    .filter(|message| !message.is_empty())
                    .unwrap_or(DENIED);
                let message = format!("{message}{REFUSED_NEXT_STEP}");
                (
                    json!({ "behavior": "deny", "message": message }),
                    false,
                    "user",
                )
            }
            End::TimedOut => (
                json!({ "behavior": "deny", "message": DENY_TIMEOUT_NOTE }),
                false,
                "timeout",
            ),
            End::Ended => {
                self.close(row, false, "system", false).await?;
                return Ok(Asked::Stopped);
            }
        };
        let frame = reply_frame(control_id, reply, tool_use_id.as_deref())?;
        let written = tokio::select! {
            biased;
            _ = stop.as_mut() => Ok(false),
            result = engine.write_all(&frame) => result.map(|()| true),
        };
        let delivered = matches!(written, Ok(true));
        let person = matches!(end, End::Person(_));
        let remember = matches!(&end, End::Person(vote) if vote.remember);
        if delivered
            && matches!(&end, End::Person(vote) if vote.allow && vote.turn)
            && let Some(key) = turn_key
        {
            self.turn_allowed.lock().expect("turn grants").insert(key);
        }
        let mut closed = if delivered {
            self.close(row, allow, source, person).await
        } else {
            self.close(row, false, "system", false).await
        };
        if let (true, true, true, Some(command), Ok(())) =
            (delivered, allow, remember, command, &closed)
        {
            closed = self.save(command).await;
        }
        if let End::Person(vote) = end {
            let _ = vote.delivered.send(delivered && closed.is_ok());
        }
        closed?;
        if written? {
            Ok(Asked::Answered)
        } else {
            Ok(Asked::Stopped)
        }
    }

    fn free_id(&self, tool_use_id: Option<&str>) -> String {
        tool_use_id
            .filter(|id| !self.turns.has_ask(&self.turn.target.thread, id))
            .map_or_else(|| Uuid::new_v4().to_string(), str::to_owned)
    }

    async fn judge(&self, tool: &str, input: &Value, summary: &str) -> io::Result<Judged> {
        let turn = self.turn.clone();
        let provider = self.provider.clone();
        let secrets = self.held.clone();
        let cwd = self.cwd.clone();
        let turn_allowed = self.turn_allowed.lock().expect("turn grants").clone();
        let tool = tool.to_owned();
        let input = input.clone();
        let summary = summary.to_owned();
        tokio::task::spawn_blocking(move || {
            let held = turn.conversations.writable.lease.blocking_lock();
            let secrets: Vec<_> = secrets.iter().map(String::as_str).collect();
            let config = read_config(&held)?;
            let bot = turn.target.bot_id.as_str();
            let explicit = tool == "Bash" && input["dangerouslyDisableSandbox"] == true;
            let line = input["command"]
                .as_str()
                .filter(|line| tool == "Bash" && !js_trim(line).is_empty());
            let command = line
                .filter(|line| !explicit && !line.contains('\0'))
                .zip(cwd.as_deref())
                .and_then(|(line, cwd)| CommandScope::checked(line, cwd, &provider, &secrets));
            let tool_key = if explicit {
                None
            } else {
                grants::tool_key(&provider, &tool, &config)
            };
            let mut judged = Judged {
                source: "no-grant",
                approve: None,
                block: None,
                command,
                tool_key,
                turn_key: None,
                explicit,
            };
            if explicit {
                judged.source = "explicit-approval-block";
                return Ok(judged);
            }
            if grants::outbound(&tool, &summary) {
                judged.source = "outbound-guard";
                return Ok(judged);
            }
            judged.turn_key = grants::turn_key(&provider, &tool, judged.tool_key.as_deref());
            let grant = if judged
                .command
                .as_ref()
                .is_some_and(|command| grants::command_saved(&held, bot, command))
            {
                Some(("command-allowlist", "saved command"))
            } else if match &judged.tool_key {
                Some(key) => {
                    let roster = read_leased_part(&held, Part::Bots)
                        .map_err(|_| io::Error::other("could not load Claude bot roster"))?;
                    grants::tool_saved(&roster, bot, &turn.target.thread, key)
                }
                None => false,
            } {
                Some(("tool-allowlist", "always allowed"))
            } else if judged
                .turn_key
                .as_ref()
                .is_some_and(|key| turn_allowed.contains(key))
            {
                Some(("turn-allow", "this request"))
            } else {
                grants::reads_own_files(held.directory(), bot, &tool, &input, cwd.as_deref())
                    .then_some(("own-files", "its own files"))
            };
            let Some((source, reason)) = grant else {
                return Ok(judged);
            };
            judged.source = source;
            judged.approve = Some(reason);
            let floor_on =
                safety_floor_enabled(&config, std::env::var("OMB_SAFETY_FLOOR").ok().as_deref());
            if let Some(line) = line.filter(|_| floor_on) {
                let home = host_home();
                let host = floor::Host {
                    mac: cfg!(target_os = "macos"),
                    home: home.as_deref(),
                };
                match floor::read(line, &host) {
                    floor::Reading::Clear => {}
                    floor::Reading::Blocked(block) => judged.block = Some(block),
                    floor::Reading::Unreadable => {
                        judged.source = "safety-floor";
                        judged.approve = None;
                    }
                }
            }
            Ok(judged)
        })
        .await
        .map_err(io::Error::other)?
    }

    async fn native_questions<S>(
        &self,
        control_id: &str,
        tool_use_id: Option<String>,
        input: Value,
        channel: Channel<'_, S>,
    ) -> io::Result<Asked>
    where
        S: Future<Output = ()>,
    {
        let Some(asked) = questions::parse(&input) else {
            let reply = json!({ "behavior": "deny", "message": questions::UNANSWERABLE });
            write_reply(channel.0, control_id, reply, tool_use_id.as_deref()).await?;
            return Ok(Asked::Answered);
        };
        let request_id = self.free_id(tool_use_id.as_deref());
        let question = Shown {
            tool: ASK_USER_QUESTION_TOOL,
            summary: questions::summary(&asked),
            choices: questions::option_choices(&asked),
            questions: Some(asked.clone()),
        };
        let (engine, stop, shown) = channel;
        let Some(vote) = self.question(&request_id, question, stop, shown).await? else {
            return Ok(Asked::Stopped);
        };
        let answers = questions::answers(vote.message.as_deref().unwrap_or_default(), &asked);
        let mut updated = input;
        updated["answers"] = Value::Object(answers);
        let reply = json!({ "behavior": "allow", "updatedInput": updated });
        let written = write_reply(engine, control_id, reply, tool_use_id.as_deref()).await;
        let _ = vote.delivered.send(written.is_ok());
        written.map(|()| Asked::Answered)
    }

    /// The `ogb` server, which the CLI reaches through this process.
    async fn mcp<S>(
        &self,
        control_id: &str,
        server: Option<String>,
        message: Option<Value>,
        (engine, stop, shown): Channel<'_, S>,
    ) -> io::Result<Asked>
    where
        S: Future<Output = ()>,
    {
        let message = message.unwrap_or_default();
        let manifest: Value = serde_json::from_str(ASK_SERVER_MANIFEST)?;
        let manifest = &manifest["ogb"];
        let mut vote = None;
        let response = if server.as_deref() != Some("ogb") {
            json!({ "error": { "code": -32601, "message": "unknown server" } })
        } else if message.get("id").is_none() {
            json!({ "result": {}, "id": 0 })
        } else {
            match message["method"].as_str() {
                Some("initialize") => json!({ "result": manifest["initializeResult"] }),
                Some("tools/list") => json!({ "result": manifest["toolsListResult"] }),
                Some("tools/call") if message["params"]["name"] == questions::ASK_USER_TOOL => {
                    let arguments = &message["params"]["arguments"];
                    let call = if !questions::valid(arguments) {
                        Err(questions::INVALID_ARGUMENTS)
                    } else {
                        questions::ask_user(arguments).ok_or(questions::NEEDS_QUESTION)
                    };
                    let call = match call {
                        Ok(call) => call,
                        Err(refusal) => {
                            let response = json!({ "result": tool_text(refusal, true) });
                            return write_mcp(engine, control_id, &message, response)
                                .await
                                .map(|()| Asked::Answered);
                        }
                    };
                    let held: Vec<_> = self.held.iter().map(String::as_str).collect();
                    let summary = match &call.several {
                        Some(several) => questions::summary(several),
                        None => ask_summary(
                            questions::ASK_USER_TOOL,
                            &json!({ "question": call.question }),
                            None,
                            &held,
                        ),
                    };
                    let question = Shown {
                        tool: questions::ASK_USER_TOOL,
                        summary,
                        choices: call.choices,
                        questions: call.several.clone(),
                    };
                    let request_id = Uuid::new_v4().to_string();
                    let Some(answered) = self.question(&request_id, question, stop, shown).await?
                    else {
                        return Ok(Asked::Stopped);
                    };
                    let text =
                        questions::reply_text(answered.message.as_deref(), call.several.as_deref());
                    vote = Some(answered);
                    json!({ "result": tool_text(&text, false) })
                }
                _ => json!({ "error": { "code": -32601, "message": "Method not found" } }),
            }
        };
        let written = write_mcp(engine, control_id, &message, response).await;
        if let Some(vote) = vote {
            let _ = vote.delivered.send(written.is_ok());
        }
        written.map(|()| Asked::Answered)
    }

    /// Shows one question card and waits for the person. A question has no timeout of its own, and one
    /// still open when the turn is stopped stays open. None when the turn was stopped.
    async fn question<S>(
        &self,
        request_id: &str,
        question: Shown,
        mut stop: Pin<&mut S>,
        shown: &Notify,
    ) -> io::Result<Option<Vote>>
    where
        S: Future<Output = ()>,
    {
        let thread = &self.turn.target.thread;
        let Some(votes) = self
            .turns
            .open_ask(thread, request_id, false, (true, false))
        else {
            return Ok(None);
        };
        let held: Vec<_> = self.held.iter().map(String::as_str).collect();
        let summary = redact_credentials(&question.summary, &held);
        let mut card = json!({
            "title": "Your bot has a question", "subtitle": summary,
            "options": [], "requestId": request_id, "requestType": "question",
        });
        let mut opened = json!({
            "type": "request.opened", "requestId": request_id, "requestType": "question",
            "tool": question.tool, "summary": summary,
        });
        if let Some(choices) = &question.choices {
            let choices = redacted(&json!(choices), &held);
            card["options"] = choices.clone();
            opened["choices"] = choices;
        }
        if let Some(asked) = &question.questions {
            let asked = redacted(&json!(asked), &held);
            card["questionRequest"] = json!({ "version": 1, "questions": asked });
            opened["questions"] = asked;
        }
        let row = match self.row(card, opened, "question").await {
            Ok(row) => row,
            Err(cause) => {
                self.turns.close_ask(thread, request_id);
                return Err(cause);
            }
        };
        shown.notify_one();
        let end = tokio::select! {
            biased;
            _ = stop.as_mut() => None,
            vote = votes => vote.ok(),
        };
        self.turns.close_ask(thread, request_id);
        let answer = end.as_ref().map(|vote| vote.message.clone());
        self.settle_question(row, answer).await?;
        Ok(end)
    }

    /// `answer` is None when the turn ended first: the request resolves and the card is left as it is.
    async fn settle_question(
        &self,
        mut row: Value,
        answer: Option<Option<String>>,
    ) -> io::Result<()> {
        self.blocking(move |turn, _, provider, held| {
            let request_id = row["card"]["requestId"].clone();
            let source = if answer.is_some() { "user" } else { "system" };
            if let Some(message) = &answer {
                row["card"]["answered"] = json!("answer");
                row["card"]["dismissed"] = json!(false);
                if let Some(message) = message.as_deref().filter(|message| !message.is_empty()) {
                    row["card"]["answeredText"] = json!(redact_credentials(message, &[]));
                }
                turn.conversations
                    .writable
                    .messages
                    .settle_permission_card(held, &turn.target.thread, &by_person(&row))?;
            }
            let mut state = turn.conversations.app.workspace.state.lock().expect("workspace lock");
            turn.publish_runtime(&mut state, provider, &turn.created_at, json!({
                "type": "request.resolved", "requestId": request_id, "behavior": "answer", "source": source,
            }));
            if answer.is_none() {
                turn.left_question.store(true, std::sync::atomic::Ordering::Relaxed);
            } else {
                set_waiting(turn, &mut state, false);
                turn.message(&mut state, "message.patch", &row, &row);
                let row = by_person(&row);
                turn.message(&mut state, "message.patch", &row, &row);
            }
            Ok(())
        })
        .await
    }

    /// Answers a request the person already granted, or one the safety floor refuses, with no card.
    async fn alone<S>(
        &self,
        control_id: &str,
        tool_use_id: Option<&str>,
        input: Value,
        card: Value,
        judged: Judged,
        (engine, mut stop): (&EngineReplies, Pin<&mut S>),
    ) -> io::Result<Asked>
    where
        S: Future<Output = ()>,
    {
        let block = judged.block;
        let allow = block.is_none();
        let reply = match &block {
            None => json!({ "behavior": "allow", "updatedInput": input }),
            Some(block) => json!({
                "behavior": "deny",
                "message": format!(
                    "Blocked by the safety floor: {}. This command is never approved automatically, at any approval level. Do not retry it or look for another way to do the same thing; tell the person what you were trying to do.{REFUSED_NEXT_STEP}",
                    block.label
                ),
            }),
        };
        let frame = reply_frame(control_id, reply, tool_use_id)?;
        let shown = card.clone();
        self.blocking(move |turn, audit, provider, held| {
            {
                let mut state = turn.conversations.app.workspace.state.lock().expect("workspace lock");
                turn.publish_runtime(&mut state, provider, &turn.created_at, json!({
                    "type": "request.opened", "requestId": shown["requestId"], "requestType": "permission",
                    "tool": shown["tool"], "summary": shown["subtitle"], "allowSession": true,
                }));
            }
            if let Some(block) = block {
                activity(turn, held, format!("notice: Blocked by the safety floor: {}", block.label))?;
                record(turn, audit, &shown, "auto-denied", "safety-floor", Some(block.rule));
            }
            Ok(())
        })
        .await?;
        let written = tokio::select! {
            biased;
            _ = stop.as_mut() => Ok(false),
            result = engine.write_all(&frame) => result.map(|()| true),
        };
        let delivered = matches!(written, Ok(true));
        let rule = judged
            .tool_key
            .filter(|_| judged.source == "tool-allowlist");
        let (source, reason) = (judged.source, judged.approve.unwrap_or_default());
        self.blocking(move |turn, audit, provider, held| {
            {
                let mut state = turn
                    .conversations
                    .app
                    .workspace
                    .state
                    .lock()
                    .expect("workspace lock");
                turn.publish_runtime(
                    &mut state,
                    provider,
                    &turn.created_at,
                    json!({
                        "type": "request.resolved", "requestId": card["requestId"],
                        "behavior": if delivered && allow { "allow" } else { "deny" },
                        "source": if delivered { "user" } else { "system" },
                    }),
                );
            }
            if delivered && allow {
                let tool = card["tool"].as_str().unwrap_or_default();
                let summary = utf16_prefix(card["subtitle"].as_str().unwrap_or_default(), 120);
                activity(turn, held, format!("approved {tool} ({reason}): {summary}"))?;
                record(turn, audit, &card, "auto-approved", source, rule.as_deref());
            }
            Ok(())
        })
        .await?;
        Ok(if written? {
            Asked::Answered
        } else {
            Asked::Stopped
        })
    }

    /// Shows the card for a request the Codex driver opened, as Node's `runtimeRequestCardFields` lays it out. The
    /// driver's own `request.resolved` ends it; nothing here answers for the person. None when the turn has no room
    /// for it or the request is already shown.
    pub(in crate::workspace) async fn codex_open(
        &self,
        event: &Value,
    ) -> io::Result<Option<CodexAsk>> {
        let Some(request_id) = event["requestId"].as_str().filter(|id| valid_ask_id(id)) else {
            return Ok(None);
        };
        let thread = &self.turn.target.thread;
        if self.turns.has_ask(thread, request_id) {
            return Ok(None);
        }
        let questions = event["questions"]
            .as_array()
            .filter(|asked| !asked.is_empty());
        let permission = event["requestType"] == "permission" && questions.is_none();
        let explicit = event["requiresExplicitApproval"] == true;
        let summary = event["summary"].as_str().unwrap_or_default();
        let tool = event["tool"].as_str().unwrap_or_default();
        let held: Vec<_> = self.held.iter().map(String::as_str).collect();
        let (title, source) = if !permission {
            ("Your bot has a question", "no-grant")
        } else if explicit {
            ("Approval needed", "explicit-approval-block")
        } else if grants::outbound(tool, summary) {
            ("Approval needed", "outbound-guard")
        } else {
            ("Approval needed", "no-grant")
        };
        let title = if permission && event["approvalScope"] == "local-computer" {
            "Local computer approval"
        } else {
            title
        };
        let options = match event["choices"]
            .as_array()
            .filter(|choices| !choices.is_empty())
        {
            Some(choices) => json!(choices),
            None if permission => json!(["Allow", "Deny"]),
            None => json!([]),
        };
        let mut card = json!({
            "title": title, "subtitle": summary, "options": options, "requestId": request_id,
            "requestType": if permission { "permission" } else { "question" },
        });
        if let Some(code) = event["summaryCode"]
            .as_str()
            .filter(|code| !code.is_empty())
        {
            card["summaryCode"] = json!(code);
            if !event["summaryParams"].is_null() {
                card["summaryParams"] = event["summaryParams"].clone();
            }
        }
        if permission {
            card["tool"] = json!(tool);
            if event["allowSession"] == true && !explicit {
                card["allowSession"] = json!(true);
            }
            if let Some(command) = event["command"]["command"]
                .as_str()
                .filter(|_| !explicit)
                .zip(event["command"]["cwd"].as_str())
                .and_then(|(line, cwd)| CommandScope::checked(line, cwd, &self.provider, &held))
            {
                card["commandAllowlist"] = json!(command);
            }
        }
        if let Some(asked) = questions {
            let mut request = json!({"version": 1, "questions": asked});
            if event["origin"] == "output" {
                request["origin"] = json!("output");
            }
            if event["declinable"] == true {
                request["declinable"] = json!(true);
            }
            card["questionRequest"] = request;
        }
        if !event["approvalScope"].is_null() {
            card["approvalScope"] = event["approvalScope"].clone();
        }
        match source {
            "outbound-guard" => {
                card["held"] = json!(HELD_OUTBOUND);
                card["heldCode"] = json!("approval.held.outbound");
            }
            "explicit-approval-block" => {
                card["held"] = json!(HELD_SANDBOX);
                card["heldCode"] = json!("approval.held.sandbox");
            }
            _ => {}
        }
        let card = redacted(&card, &held);
        let Some(votes) = self.turns.open_ask(
            thread,
            request_id,
            card.get("commandAllowlist").is_some(),
            (!permission, !permission),
        ) else {
            return Ok(None);
        };
        let mut shown = event.clone();
        if let Some(fields) = shown.as_object_mut() {
            fields.remove("command");
            fields.remove("commandLine");
            fields.remove("reads");
        }
        match self.row_of(card, shown, source, false).await {
            Ok(row) => Ok(Some(CodexAsk { row, votes })),
            Err(cause) => {
                self.turns.close_ask(thread, request_id);
                Err(cause)
            }
        }
    }

    /// The driver says the request is over: the card settles as Node's `settleRequestCard` leaves it, and the turn
    /// no longer waits on the person. `person` is set when a person's answer ended it: the words they gave, if any.
    /// The row as it now stands.
    pub(in crate::workspace) async fn codex_resolved(
        &self,
        mut row: Value,
        event: &Value,
        person: Option<Option<String>>,
    ) -> io::Result<Value> {
        let request_id = row["card"]["requestId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        self.turns.close_ask(&self.turn.target.thread, &request_id);
        let persistent = row["card"]["requestType"] == "question";
        let source = event["source"].as_str().unwrap_or_default();
        let settles = row["card"]["answered"].is_null() && (!persistent || source == "user");
        if settles {
            row["card"]["answered"] = json!(event["behavior"].as_str().unwrap_or("deny"));
            row["card"]["dismissed"] = json!(!persistent && source != "user");
            if source == "timeout" && !persistent {
                row["card"]["expired"] = json!(true);
            }
        }
        let mut frames = Vec::new();
        if settles {
            frames.push(row.clone());
        }
        if let Some(words) = person {
            if let Some(words) = words.filter(|words| !words.is_empty()) {
                row["card"]["answeredText"] = json!(words);
                frames.push(row.clone());
            }
            row = by_person(&row);
            frames.push(row.clone());
        }
        let left_open = persistent && !settles;
        let decided = row.clone();
        self.blocking(move |turn, audit, _, held| {
            for frame in &frames {
                turn.conversations
                    .writable
                    .messages
                    .settle_permission_card(held, &turn.target.thread, frame)?;
            }
            if left_open {
                turn.left_question
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
            let mut state = turn
                .conversations
                .app
                .workspace
                .state
                .lock()
                .expect("workspace lock");
            for frame in &frames {
                turn.message(&mut state, "message.patch", frame, frame);
            }
            set_waiting(turn, &mut state, false);
            drop(state);
            if decided["card"]["requestType"] == "permission"
                && decided["card"]["answeredBy"].is_object()
            {
                let decision = if decided["card"]["answered"] == "allow" {
                    "user-approved"
                } else {
                    "user-denied"
                };
                record(turn, audit, &decided["card"], decision, "user", None);
            }
            Ok(())
        })
        .await?;
        Ok(row)
    }

    /// The driver could not take the person's answer: the request is no longer open.
    pub(in crate::workspace) async fn codex_unavailable(
        &self,
        mut row: Value,
    ) -> io::Result<Value> {
        if row["card"]["answered"].is_null() {
            row["card"]["answered"] = json!("unavailable");
            row["card"]["dismissed"] = json!(true);
        }
        let shown = row.clone();
        self.blocking(move |turn, _, _, held| {
            turn.conversations.writable.messages.settle_permission_card(
                held,
                &turn.target.thread,
                &shown,
            )?;
            activity_ok(
                turn,
                held,
                "Couldn't deliver that answer — the request is no longer open, so the action was not run".to_owned(),
                false,
            )?;
            let mut state = turn.conversations.app.workspace.state.lock().expect("workspace lock");
            turn.message(&mut state, "message.patch", &shown, &shown);
            Ok(())
        })
        .await?;
        Ok(row)
    }

    pub(in crate::workspace) async fn codex_remember(&self, row: &Value) -> io::Result<()> {
        match serde_json::from_value::<CommandScope>(row["card"]["commandAllowlist"].clone()) {
            Ok(command) => self.save(command).await,
            Err(_) => Ok(()),
        }
    }

    /// The engine took its request back, so the turn goes on without an answer.
    pub(in crate::workspace) async fn withdrawn(&self) -> io::Result<()> {
        self.blocking(|turn, _, _, _| {
            let mut state = turn
                .conversations
                .app
                .workspace
                .state
                .lock()
                .expect("workspace lock");
            set_waiting(turn, &mut state, false);
            Ok(())
        })
        .await
    }

    async fn save(&self, command: CommandScope) -> io::Result<()> {
        self.blocking(move |turn, _, _, held| {
            if grants::save_command(held, &turn.target.bot_id, &command).is_err() {
                activity(turn, held, RULE_NOT_SAVED.to_owned())?;
            }
            Ok(())
        })
        .await
    }

    async fn blocking(
        &self,
        work: impl FnOnce(&RunningTurn, &audit::Audit, &str, &WorkspaceLease) -> io::Result<()>
        + Send
        + 'static,
    ) -> io::Result<()> {
        let turn = self.turn.clone();
        let audit = self.audit.clone();
        let provider = self.provider.clone();
        tokio::task::spawn_blocking(move || {
            let held = turn.conversations.writable.lease.blocking_lock();
            work(&turn, &audit, &provider, &held)
        })
        .await
        .map_err(io::Error::other)?
    }

    async fn open(
        &self,
        card: Value,
        request_id: &str,
        tool: &str,
        summary: &str,
        source: &'static str,
    ) -> io::Result<Value> {
        let mut opened = json!({
            "type": "request.opened", "requestId": request_id, "requestType": "permission",
            "tool": tool, "summary": summary, "allowSession": true,
        });
        if source == "explicit-approval-block" {
            opened["requiresExplicitApproval"] = json!(true);
        }
        self.row(card, opened, source).await
    }

    async fn row(&self, card: Value, opened: Value, source: &'static str) -> io::Result<Value> {
        self.row_of(card, opened, source, true).await
    }

    /// `tied`: the row names its turn, as a Claude card does and a Codex card does not.
    async fn row_of(
        &self,
        card: Value,
        opened: Value,
        source: &'static str,
        tied: bool,
    ) -> io::Result<Value> {
        let turn = self.turn.clone();
        let audit = self.audit.clone();
        let provider = self.provider.clone();
        tokio::task::spawn_blocking(move || {
            let held = turn.conversations.writable.lease.blocking_lock();
            let row = turn.conversations.writable.messages.append_turn_row(
                &held,
                &turn.target,
                &turn.turn_id,
                &turn.request_id,
                json!({ "kind": "options", "card": card, "turnId": if tied { json!(turn.turn_id) } else { Value::Null } }),
            )?;
            // A question card carries no tool; its decision row still names the one that asked.
            let mut decided = row["card"].clone();
            decided["tool"] = opened["tool"].clone();
            record(&turn, &audit, &decided, "card-shown", source, None);
            let mut state = turn
                .conversations
                .app
                .workspace
                .state
                .lock()
                .expect("workspace lock");
            turn.publish_runtime(&mut state, &provider, &turn.created_at, opened);
            set_waiting(&turn, &mut state, true);
            turn.message(&mut state, "message", &row, &row);
            Ok(row)
        })
        .await
        .map_err(io::Error::other)?
    }

    async fn close(
        &self,
        mut row: Value,
        allow: bool,
        source: &'static str,
        person: bool,
    ) -> io::Result<()> {
        let request_id = row["card"]["requestId"]
            .as_str()
            .expect("card request ID")
            .to_owned();
        self.turns.close_ask(&self.turn.target.thread, &request_id);
        let behavior = if allow { "allow" } else { "deny" };
        row["card"]["answered"] = json!(behavior);
        row["card"]["dismissed"] = json!(source != "user");
        if source == "timeout" {
            row["card"]["expired"] = json!(true);
        }
        let turn = self.turn.clone();
        let audit = self.audit.clone();
        let provider = self.provider.clone();
        tokio::task::spawn_blocking(move || {
            let held = turn.conversations.writable.lease.blocking_lock();
            turn.conversations
                .writable
                .messages
                .settle_permission_card(
                    &held,
                    &turn.target.thread,
                    &if person { by_person(&row) } else { row.clone() },
                )?;
            if person {
                let decision = if allow { "user-approved" } else { "user-denied" };
                record(&turn, &audit, &row["card"], decision, "user", None);
            }
            let mut state = turn.conversations.app.workspace.state.lock().expect("workspace lock");
            turn.publish_runtime(&mut state, &provider, &turn.created_at, json!({
                "type": "request.resolved", "requestId": request_id, "behavior": behavior, "source": source,
            }));
            if source != "system" {
                set_waiting(&turn, &mut state, false);
            }
            turn.message(&mut state, "message.patch", &row, &row);
            if person {
                let row = by_person(&row);
                turn.message(&mut state, "message.patch", &row, &row);
            }
            Ok(())
        })
        .await
        .map_err(io::Error::other)?
    }
}

pub(super) fn by_person(row: &Value) -> Value {
    let mut row = row.clone();
    row["card"]["answeredBy"] = json!({ "kind": "loopback" });
    row
}

fn activity(turn: &RunningTurn, held: &WorkspaceLease, name: String) -> io::Result<()> {
    activity_ok(turn, held, name, true)
}

fn activity_ok(
    turn: &RunningTurn,
    held: &WorkspaceLease,
    name: String,
    ok: bool,
) -> io::Result<()> {
    let tool = json!({ "name": redact_credentials(&name, &[]), "ok": ok });
    let row = turn.conversations.writable.messages.append_turn_row(
        held,
        &turn.target,
        &turn.turn_id,
        &turn.request_id,
        json!({ "kind": "activity", "tool": tool }),
    )?;
    let mut state = turn
        .conversations
        .app
        .workspace
        .state
        .lock()
        .expect("workspace lock");
    turn.message(&mut state, "message", &row, &row);
    Ok(())
}

fn read_config(held: &WorkspaceLease) -> io::Result<Value> {
    let bytes = provider_settings::read_config(&held.open_root()?)?;
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn record(
    turn: &RunningTurn,
    audit: &audit::Audit,
    card: &Value,
    decision: &str,
    source: &str,
    rule: Option<&str>,
) {
    let name = {
        let state = turn
            .conversations
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock");
        state.snapshot["bots"]
            .as_array()
            .expect("projected bots")
            .iter()
            .find(|bot| bot["id"] == turn.target.bot_id)
            .and_then(|bot| bot["name"].as_str())
            .map(str::to_owned)
    };
    let saved = audit.append(audit::Journal::Decisions, |at| {
        let mut entry = json!({
            "at": at, "decision": decision, "source": source,
            "threadId": turn.target.thread, "botId": turn.target.bot_id,
            "summary": card["subtitle"], "requestId": card["requestId"],
        });
        entry["tool"] = card["tool"].clone();
        if let Some(name) = name {
            entry["botName"] = json!(redact_credentials(&name, &[]));
        }
        if let Some(rule) = rule {
            entry["rule"] = json!(rule);
        }
        if source == "user" {
            entry["actor"] = json!({ "kind": "loopback" });
        }
        std::iter::once(entry)
    });
    if saved.is_err() {
        eprintln!("Claude dispatch: could not append an approval decision");
    }
}

fn set_waiting(turn: &RunningTurn, state: &mut OrderedState, waiting: bool) {
    let Some(bot) = turn.bot(state) else { return };
    if let Some(task) = bot["tasks"]
        .as_array_mut()
        .expect("projected tasks")
        .iter_mut()
        .find(|task| task["threadId"] == turn.target.thread)
    {
        task["busy"] = json!(true);
        task["activity"] = json!(if waiting { "waiting-on-you" } else { "working" });
    }
    let tasks = bot["tasks"].as_array().expect("projected tasks");
    let activity = ACTIVITY_ORDER
        .into_iter()
        .find(|activity| tasks.iter().any(|task| task["activity"] == *activity))
        .unwrap_or("idle");
    bot["busy"] = json!(tasks.iter().any(|task| task["busy"] == true));
    bot["activity"] = json!(activity);
    let shown = crate::workspace::writable::settings(bot);
    turn.conversations.app.workspace.publish(state, shown);
}

fn valid_ask_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

async fn write_reply(
    engine: &EngineReplies,
    control_id: &str,
    reply: Value,
    tool_use_id: Option<&str>,
) -> io::Result<()> {
    engine
        .write_all(&reply_frame(control_id, reply, tool_use_id)?)
        .await
}

/// What a question card is made of, before redaction.
struct Shown {
    tool: &'static str,
    summary: String,
    choices: Option<Vec<String>>,
    questions: Option<Vec<Value>>,
}

/// The engine's input, the turn's Stop and the signal that a card waits.
type Channel<'a, S> = (&'a EngineReplies, Pin<&'a mut S>, &'a Notify);

fn redacted(value: &Value, held: &[&str]) -> Value {
    match value {
        Value::String(text) => json!(redact_credentials(text, held)),
        Value::Array(rows) => rows.iter().map(|row| redacted(row, held)).collect(),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(name, value)| (name.clone(), redacted(value, held)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn tool_text(text: &str, is_error: bool) -> Value {
    let mut result = json!({ "content": [{ "type": "text", "text": text }] });
    if is_error {
        result["isError"] = json!(true);
    }
    result
}

async fn write_mcp(
    engine: &EngineReplies,
    control_id: &str,
    request: &Value,
    mut response: Value,
) -> io::Result<()> {
    response["jsonrpc"] = json!("2.0");
    if response.get("id").is_none() {
        response["id"] = request["id"].clone();
    }
    write_reply(
        engine,
        control_id,
        json!({ "mcp_response": response }),
        None,
    )
    .await
}

fn reply_frame(
    control_id: &str,
    mut reply: Value,
    tool_use_id: Option<&str>,
) -> io::Result<Vec<u8>> {
    if control_id.is_empty() || control_id.len() > 256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid engine control request ID",
        ));
    }
    if let Some(id) = tool_use_id {
        reply["toolUseID"] = json!(id);
    }
    let mut line = serde_json::to_vec(&json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": control_id, "response": reply },
    }))?;
    line.push(b'\n');
    Ok(line)
}

fn ask_summary(tool: &str, input: &Value, ordered: Option<&Ordered>, held: &[&str]) -> String {
    let cut = |text: &str, limit: usize| {
        let redacted = redact_credentials(text, held);
        utf16_prefix(js_trim(&redacted), limit).to_owned()
    };
    if let Some(fields) = input.as_object() {
        if let Some(Value::String(question)) = fields.get("question") {
            return cut(question, QUESTION_MAX);
        }
        for key in ["command", "url"] {
            if let Some(Value::String(text)) = fields.get(key) {
                return cut(text, SUMMARY_MAX);
            }
        }
        let text = match ordered {
            Some(ordered @ Ordered::Object(_)) => ordered.stringify(),
            _ => serde_json::to_string(input).unwrap_or_default(),
        };
        if text != "{}" {
            return cut(&text, SUMMARY_MAX);
        }
    }
    if tool.is_empty() {
        "tool".to_owned()
    } else {
        tool.to_owned()
    }
}

pub(super) fn js_trim(text: &str) -> &str {
    // U+0085 is white space to Rust and not to JavaScript.
    text.trim_matches(|ch: char| (ch.is_whitespace() && ch != '\u{85}') || ch == '\u{feff}')
}

pub(super) fn utf16_prefix(text: &str, limit: usize) -> &str {
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        units += ch.len_utf16();
        if units > limit {
            return &text[..index];
        }
    }
    text
}

fn ordered_input(line: &[u8]) -> Option<Ordered> {
    #[derive(Deserialize)]
    struct Frame {
        request: Request,
    }
    #[derive(Deserialize)]
    struct Request {
        input: Option<Ordered>,
    }
    serde_json::from_slice::<Frame>(line).ok()?.request.input
}

enum Ordered {
    Null,
    Bool(bool),
    Number(serde_json::Number),
    String(String),
    Array(Vec<Ordered>),
    Object(Vec<(String, Ordered)>),
}

impl Ordered {
    fn stringify(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }

    fn write(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Self::Number(number) => match number.as_f64() {
                Some(value) if number.is_f64() && value.fract() == 0.0 && value.abs() < 1e21 => {
                    out.push_str(&format!("{value:.0}"));
                }
                _ => out.push_str(&number.to_string()),
            },
            Self::String(text) => {
                out.push_str(&serde_json::to_string(text).expect("string encodes"));
            }
            Self::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    item.write(out);
                }
                out.push(']');
            }
            Self::Object(fields) => {
                out.push('{');
                for (index, (key, value)) in fields.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push_str(&serde_json::to_string(key).expect("key encodes"));
                    out.push(':');
                    value.write(out);
                }
                out.push('}');
            }
        }
    }
}

impl<'de> Deserialize<'de> for Ordered {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OrderedVisitor;
        impl<'de> Visitor<'de> for OrderedVisitor {
            type Value = Ordered;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a JSON value")
            }
            fn visit_unit<E>(self) -> Result<Ordered, E> {
                Ok(Ordered::Null)
            }
            fn visit_none<E>(self) -> Result<Ordered, E> {
                Ok(Ordered::Null)
            }
            fn visit_bool<E>(self, value: bool) -> Result<Ordered, E> {
                Ok(Ordered::Bool(value))
            }
            fn visit_i64<E>(self, value: i64) -> Result<Ordered, E> {
                Ok(Ordered::Number(value.into()))
            }
            fn visit_u64<E>(self, value: u64) -> Result<Ordered, E> {
                Ok(Ordered::Number(value.into()))
            }
            fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<Ordered, E> {
                serde_json::Number::from_f64(value)
                    .map(Ordered::Number)
                    .ok_or_else(|| E::custom("non-finite number"))
            }
            fn visit_str<E>(self, value: &str) -> Result<Ordered, E> {
                Ok(Ordered::String(value.to_owned()))
            }
            fn visit_string<E>(self, value: String) -> Result<Ordered, E> {
                Ok(Ordered::String(value))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Ordered, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Ordered::Array(items))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Ordered, A::Error> {
                let mut fields: Vec<(String, Ordered)> = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, Ordered>()? {
                    match fields.iter_mut().find(|(seen, _)| *seen == key) {
                        Some(field) => field.1 = value,
                        None => fields.push((key, value)),
                    }
                }
                Ok(Ordered::Object(fields))
            }
        }
        deserializer.deserialize_any(OrderedVisitor)
    }
}

/// The home directory the safety floor protects.
fn host_home() -> Option<String> {
    // As Node's `os.homedir()`: `HOME`, or the password database when it is unset.
    std::env::home_dir().and_then(|home| home.into_os_string().into_string().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_follows_node_field_order_and_limits() {
        let line = br#"{"type":"control_request","request_id":"r","request":{"subtype":"can_use_tool","tool_name":"Write","input":{"file_path":"notes.txt","content":"draft","n":1.0}}}"#;
        let input = json!({"file_path": "notes.txt", "content": "draft", "n": 1.0});
        assert_eq!(
            ask_summary("Write", &input, ordered_input(line).as_ref(), &[]),
            r#"{"file_path":"notes.txt","content":"draft","n":1}"#
        );
        assert_eq!(
            ask_summary("Bash", &json!({"command": " echo hi \n"}), None, &[]),
            "echo hi"
        );
        assert_eq!(
            ask_summary("WebFetch", &json!({"url": "https://a.example"}), None, &[]),
            "https://a.example"
        );
        assert_eq!(ask_summary("Glob", &json!({}), None, &[]), "Glob");
        assert_eq!(ask_summary("", &json!({}), None, &[]), "tool");
        let long = "é".repeat(150) + &"😀".repeat(10);
        assert_eq!(
            ask_summary("Bash", &json!({"command": long}), None, &[])
                .encode_utf16()
                .count(),
            170
        );
        let emoji = "a".repeat(199) + "😀";
        assert_eq!(
            ask_summary("Bash", &json!({"command": emoji}), None, &[]),
            "a".repeat(199)
        );
        assert_eq!(
            ask_summary(
                "Bash",
                &json!({"command": "export TOKEN=held-session-value"}),
                None,
                &["held-session-value"]
            ),
            "export TOKEN=••••••"
        );
    }

    #[test]
    fn duplicate_keys_keep_first_position_and_last_value() {
        let line = br#"{"request":{"input":{"b":1,"a":2,"b":3}}}"#;
        assert_eq!(ordered_input(line).unwrap().stringify(), r#"{"b":3,"a":2}"#);
    }

    #[test]
    fn the_floor_knows_the_home_directory_without_the_variable() {
        const CHILD: &str = "OMB_TEST_WITHOUT_HOME";
        if std::env::var_os(CHILD).is_none() {
            let name = std::thread::current().name().unwrap().to_owned();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([name.as_str(), "--exact"])
                .env(CHILD, "1")
                .env_remove("HOME")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let home = host_home().expect("home from the password database");
        let host = floor::Host {
            mac: cfg!(target_os = "macos"),
            home: Some(&home),
        };
        assert!(matches!(
            floor::read(&format!("rm -rf '{home}'"), &host),
            floor::Reading::Blocked(_)
        ));
    }

    #[test]
    fn reply_carries_only_a_valid_tool_use_id() {
        let frame =
            reply_frame("control-1", json!({"behavior": "allow"}), Some("toolu_1")).unwrap();
        let parsed: Value = serde_json::from_slice(&frame).unwrap();
        assert_eq!(parsed["response"]["response"]["toolUseID"], "toolu_1");
        assert_eq!(parsed["response"]["request_id"], "control-1");
        assert!(reply_frame("", json!({}), None).is_err());
        assert!(!valid_ask_id("bad id!"));
        assert!(!valid_ask_id(&"x".repeat(129)));
        assert!(valid_ask_id("toolu_01-AB"));
    }
}
