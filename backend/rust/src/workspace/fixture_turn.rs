use omb_backend::companion::direct::origin::{
    CompanionQueue, CompanionSend, CompanionStop, DATA_MESSAGE_BODY_LIMIT, MESSAGE_BODY_ERROR,
};
mod edit;
mod live;
mod room;
pub(super) use super::writable::{is_task_id, unpinned_client_refusal};
pub(super) use live::Slot as TurnSlot;

use super::{
    FixtureRouter, Workspace,
    audit::Audit,
    companion_queue_id, companion_queues,
    history::{
        Completion, EditSource, FIXTURE_APPROVAL_COMMAND, History, QueueCancellation, SendReceipt,
        TurnUsage,
    },
    turn_text::{DataContext, TurnText, chat_body},
};
use crate::desktop::FixturePeer;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, post};
use axum::{Json, Router};
use omb_backend::registry::DesktopSendId;
use omb_backend::workspace_lease::WorkspaceLease;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io;
use std::path::{Path as FsPath, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{Mutex, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore, oneshot};
use tokio::time::{Instant, sleep_until};
use uuid::Uuid;

const ENGINE_OUTPUT_MAX: usize = 64 * 1024;
const REPLAY_ENVELOPE_ALLOWANCE: usize = 256;
const ENGINE_TIMEOUT: Duration = Duration::from_secs(5);
// Claude Code 2.1.282 can report zero queued turns before picking up a steer.
const STEER_START_GRACE: Duration = Duration::from_secs(2);
const MAX_UNACKNOWLEDGED_STEERS: usize = 32;

#[derive(Clone)]
struct TurnRouter {
    app: FixtureRouter,
    audit: Arc<Audit>,
    lease: Arc<Mutex<WorkspaceLease>>,
    pending: Arc<Semaphore>,
    history: Arc<History>,
    engine: Arc<Engine>,
    live: Arc<live::Slot>,
    room_control: Arc<std::sync::Mutex<room::Control>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Send {
    text: Option<Value>,
    #[serde(default, deserialize_with = "super::task_writes::present_value")]
    thread_id: Option<Value>,
    #[serde(default, deserialize_with = "super::task_writes::present_value")]
    send_id: Option<Value>,
    follow_up: Option<Value>,
    data_context: Option<Value>,
}

#[derive(Clone, Copy)]
enum FollowUp {
    Queue,
    Steer,
    Restart,
}

impl FollowUp {
    fn parse(value: Option<&Value>) -> Result<Option<Self>, ()> {
        let Some(value) = value else {
            return Ok(None);
        };
        match value.as_str() {
            Some("queue") => Ok(Some(Self::Queue)),
            Some("steer") => Ok(Some(Self::Steer)),
            Some("restart") => Ok(Some(Self::Restart)),
            _ => Err(()),
        }
    }
}

struct TurnTarget {
    bot_id: String,
    thread: String,
}

impl TurnTarget {
    fn local(bot_id: &str, task: &Value) -> Option<Self> {
        if task["botApi"] == true {
            return None;
        }
        Some(Self {
            bot_id: bot_id.to_owned(),
            thread: task["threadId"]
                .as_str()
                .expect("projected thread")
                .to_owned(),
        })
    }
}

fn api_thread_refusal() -> Response {
    error(
        StatusCode::CONFLICT,
        "Bot API conversation requires Node execution",
    )
}

struct PreparedSend {
    target: TurnTarget,
    text: TurnText,
    send_id: Option<DesktopSendId>,
    edit: Option<EditSource>,
}

struct Engine {
    node: PathBuf,
    replies: String,
    mode: EngineMode,
}

enum EngineMode {
    Happy,
    Approval,
    Hang {
        release: PathBuf,
        delta: Option<String>,
    },
    Slow(PathBuf),
    LateSteer {
        release: PathBuf,
        continuation: PathBuf,
    },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum EngineFrame {
    Assistant {
        message: AssistantMessage,
        parent_tool_use_id: Option<String>,
    },
    StreamEvent {
        event: StreamEvent,
        parent_tool_use_id: Option<String>,
    },
    Result {
        is_error: bool,
        usage: Option<ClaudeUsage>,
        total_cost_usd: Option<f64>,
        queued_turn_count: Option<u64>,
    },
    System {
        subtype: String,
    },
    User {
        uuid: Option<String>,
        #[serde(default, rename = "isReplay")]
        is_replay: bool,
    },
    ControlRequest {
        request_id: String,
        request: EngineControl,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
enum EngineControl {
    CanUseTool {
        tool_name: Option<String>,
        input: Option<Value>,
        tool_use_id: Option<String>,
    },
    #[serde(other)]
    Unsupported,
}

impl EngineControl {
    fn fixture_approval(&self) -> bool {
        matches!(self, Self::CanUseTool { tool_name: Some(tool), input: Some(input), .. }
            if tool == "Bash" && input == &json!({ "command": FIXTURE_APPROVAL_COMMAND }))
    }

    fn response_frame(self, id: &str, decision: Option<live::Decision>) -> io::Result<Vec<u8>> {
        if id.is_empty() || id.len() > 256 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid engine control request ID",
            ));
        }
        let response = match self {
            Self::CanUseTool { tool_use_id, .. } => {
                let mut reply = match decision {
                    Some(live::Decision::Allow) => {
                        json!({ "behavior": "allow", "updatedInput": { "command": FIXTURE_APPROVAL_COMMAND } })
                    }
                    Some(live::Decision::Deny) => {
                        json!({ "behavior": "deny", "message": concat!(
                            "Denied from OpenMausBot",
                            " Tell the person in one line what you did not do, offer the simplest other way (for a file: drag it into the chat or paste its text), and say what you will deliver once you have it.",
                        ) })
                    }
                    None => {
                        json!({ "behavior": "deny", "message": "Tool approval is unavailable in the Rust fixture." })
                    }
                };
                if let Some(tool_use_id) = tool_use_id.filter(|id| {
                    !id.is_empty()
                        && id.len() <= 128
                        && id
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
                }) {
                    reply["toolUseID"] = json!(tool_use_id);
                }
                json!({ "subtype": "success", "request_id": id, "response": reply })
            }
            Self::Unsupported => {
                json!({ "subtype": "error", "request_id": id, "error": "unsupported engine control request" })
            }
        };
        let mut line =
            serde_json::to_vec(&json!({ "type": "control_response", "response": response }))?;
        line.push(b'\n');
        Ok(line)
    }
}

#[derive(Deserialize)]
struct ClaudeUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
}

impl From<ClaudeUsage> for TurnUsage {
    fn from(raw: ClaudeUsage) -> Self {
        Self {
            input: raw
                .input_tokens
                .unwrap_or(0)
                .saturating_add(raw.cache_read_input_tokens.unwrap_or(0))
                .saturating_add(raw.cache_creation_input_tokens.unwrap_or(0)),
            output: raw.output_tokens.unwrap_or(0),
            cached_input: raw.cache_read_input_tokens,
        }
    }
}

#[derive(Deserialize)]
struct AssistantMessage {
    content: Vec<Content>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Content {
    Text {
        text: String,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum StreamEvent {
    ContentBlockDelta {
        delta: Delta,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Delta {
    TextDelta {
        text: String,
    },
    #[serde(other)]
    Other,
}

enum EngineText {
    Delta(String),
    Committed(String),
}

enum EngineEnd {
    Completed(Completion),
    Stopped,
}

enum ReplyResult {
    Pending,
    Held {
        result: Completion,
        start_by: Option<Instant>,
    },
    Finished(Completion),
}

fn merge_native_result(previous: ReplyResult, mut latest: Completion) -> Completion {
    if let ReplyResult::Held { result, .. } = previous {
        latest.cost = latest.cost.or(result.cost);
        latest.usage = match (result.usage, latest.usage) {
            (Some(a), Some(b)) => Some(TurnUsage {
                input: a.input.saturating_add(b.input),
                output: a.output.saturating_add(b.output),
                cached_input: match (a.cached_input, b.cached_input) {
                    (Some(a), Some(b)) => Some(a.saturating_add(b)),
                    (a, b) => a.or(b),
                },
            }),
            (a, b) => b.or(a),
        };
    }
    latest
}

enum EngineSteering {
    Bot(live::Steering),
    Room(room::Steering),
}

enum EngineSteer<'a> {
    Bot(&'a live::Steering, live::SteerRequest),
    Room(&'a room::Steering, room::SteerRequest),
}

impl EngineSteering {
    async fn next(&mut self) -> Option<EngineSteer<'_>> {
        match self {
            Self::Bot(queue) => queue
                .next()
                .await
                .map(|request| EngineSteer::Bot(queue, request)),
            Self::Room(queue) => queue
                .next()
                .await
                .map(|request| EngineSteer::Room(queue, request)),
        }
    }
}

impl EngineSteer<'_> {
    async fn apply(
        self,
        input: &mut tokio::process::ChildStdin,
        deadline: Instant,
    ) -> live::SteerWrite {
        match self {
            Self::Bot(queue, request) => queue.apply(request, input, deadline).await,
            Self::Room(queue, request) => queue.apply(request, input, deadline).await,
        }
    }
}

impl Engine {
    fn is_live(&self) -> bool {
        !matches!(self.mode, EngineMode::Happy)
    }

    async fn answer(&self, home: &FsPath, text: &str) -> io::Result<Vec<String>> {
        let mut replies = Vec::new();
        self.read_reply(home, text, None, None, std::future::pending(), |event| {
            if let EngineText::Committed(text) = event {
                replies.push(text);
            }
            std::future::ready(Ok(()))
        })
        .await?;
        Ok(replies)
    }

    async fn read_reply<F: Future<Output = io::Result<()>>>(
        &self,
        home: &FsPath,
        text: &str,
        mut steering: Option<EngineSteering>,
        recorder: Option<&Arc<live::Recorder>>,
        stop: impl Future<Output = ()>,
        mut observe: impl FnMut(EngineText) -> F,
    ) -> io::Result<EngineEnd> {
        let mut stop = std::pin::pin!(stop);
        let script =
            FsPath::new(env!("CARGO_MANIFEST_DIR")).join("../../server/testing/fake-claude-cli.ts");
        let mut command = Command::new(&self.node);
        command
            .arg(script)
            .args([
                "--output-format",
                "stream-json",
                "--input-format",
                "stream-json",
                "--replay-user-messages",
                "--permission-mode",
                "default",
                "--permission-prompt-tool",
                "stdio",
            ])
            .env_clear()
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("TMPDIR", home)
            .env("FAKE_CLAUDE_MODE", "happy")
            .env("FAKE_CLAUDE_TOOL_CALLS", "[]")
            .env("FAKE_CLAUDE_EXIT_AFTER_TURN", "1")
            .env("FAKE_CLAUDE_REPLIES", &self.replies)
            .env(
                "FAKE_CLAUDE_LAUNCHES",
                home.join("fixture-engine-launches.jsonl"),
            )
            .env(
                "FAKE_CLAUDE_STEER_LOG",
                home.join("fixture-engine-steers.jsonl"),
            )
            .current_dir(home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if std::env::var("OMB_CONTRACT_ENGINE_PROMPTS").as_deref() == Ok("1") {
            command.env(
                "FAKE_CLAUDE_PROMPTS",
                home.join("fixture-engine-prompts.jsonl"),
            );
        }
        if let Some(asks) = std::env::var_os("FAKE_CLAUDE_PERMISSION_ASKS") {
            command
                .env("FAKE_CLAUDE_PERMISSION_ASKS", asks)
                .env(
                    "FAKE_CLAUDE_PERMISSION_LOG",
                    home.join("fixture-engine-permissions.jsonl"),
                )
                .env(
                    "FAKE_CLAUDE_CONTROL_LOG",
                    home.join("fixture-engine-control.jsonl"),
                );
        }
        match &self.mode {
            EngineMode::Happy | EngineMode::Approval => {}
            EngineMode::Hang { release, delta } => {
                command
                    .env("FAKE_CLAUDE_MODE", "hang")
                    .env("FAKE_CLAUDE_RELEASE", release);
                if let Some(delta) = delta {
                    command.env("FAKE_CLAUDE_HANG_DELTA", delta);
                }
            }
            EngineMode::Slow(release) => {
                command
                    .env("FAKE_CLAUDE_MODE", "slow")
                    .env("FAKE_CLAUDE_SLOW_FINISH_GATE", release);
            }
            EngineMode::LateSteer {
                release,
                continuation,
            } => {
                command
                    .env("FAKE_CLAUDE_MODE", "slow")
                    .env("FAKE_CLAUDE_SLOW_FINISH_GATE", release)
                    .env("FAKE_CLAUDE_LATE_STEER_GATE", continuation)
                    .env("FAKE_CLAUDE_QUEUED_TURN_COUNT", "zero");
            }
        }
        let mut child = command.spawn()?;
        let expires = Instant::now() + ENGINE_TIMEOUT;
        let mut deadline = std::pin::pin!(tokio::time::sleep_until(expires));
        let result = async {
            let mut stdin = child.stdin.take().expect("engine input pipe");
            let initial_id = Uuid::new_v4();
            let input = user_frame(text, initial_id)?;
            let mut initial_replay = Some(input.len() + REPLAY_ENVELOPE_ALLOWANCE);
            tokio::select! {
                biased;
                _ = &mut stop => return Ok(EngineEnd::Stopped),
                _ = &mut deadline => return Err(io::ErrorKind::TimedOut.into()),
                result = stdin.write_all(&input) => result?,
            }
            let mut stdin = Some(stdin);
            drop(input);
            let mut output = BufReader::new(child.stdout.take().expect("engine output pipe"));
            let mut line = Vec::new();
            let mut consumed = 0;
            let mut saw_delta = false;
            let mut reply_result = ReplyResult::Pending;
            let mut unacknowledged = HashMap::new();
            let mut saw_reply = false;
            loop {
                let start_by = match &reply_result {
                    ReplyResult::Held { start_by, .. } => *start_by,
                    _ => None,
                };
                let remaining = ENGINE_OUTPUT_MAX - consumed;
                let line_cap = unacknowledged.values().copied().chain(initial_replay)
                    .fold(remaining, usize::max);
                tokio::select! {
                    biased;
                    _ = &mut stop => return Ok(EngineEnd::Stopped),
                    _ = async { sleep_until(start_by.expect("steer start deadline")).await }, if start_by.is_some() => {
                        if let ReplyResult::Held { result, .. } = reply_result
                            && saw_reply
                        {
                            child.kill().await?;
                            return Ok(EngineEnd::Completed(result));
                        }
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    _ = &mut deadline => return Err(io::ErrorKind::TimedOut.into()),
                    result = async {
                        let allowance = line_cap.saturating_sub(line.len()) + 1;
                        (&mut output).take(allowance as u64).read_until(b'\n', &mut line).await
                    } => { result?; },
                    request = async { steering.as_mut().expect("steering enabled").next().await },
                    if steering.is_some() && !matches!(reply_result, ReplyResult::Finished(_))
                        && unacknowledged.len() < MAX_UNACKNOWLEDGED_STEERS => {
                        let outcome = match request {
                            Some(request) => request.apply(stdin.as_mut().expect("steering input"), expires).await,
                            None => live::SteerWrite::CloseInput,
                        };
                        match outcome {
                            live::SteerWrite::Sent { id, bytes } => {
                                unacknowledged.insert(id, bytes + REPLAY_ENVELOPE_ALLOWANCE);
                                if let ReplyResult::Held { start_by: Some(start_by), .. } = &mut reply_result {
                                    *start_by = Instant::now() + STEER_START_GRACE;
                                }
                            }
                            live::SteerWrite::CloseInput => {
                                steering = None;
                                stdin = None;
                            }
                            live::SteerWrite::NoFrame => {}
                        }
                        continue;
                    }
                };
                if line.is_empty() {
                    break;
                }
                let too_large = || io::Error::other("fixture engine output exceeded limit");
                if line.len() > line_cap {
                    return Err(too_large());
                }
                let frame = if matches!(reply_result, ReplyResult::Finished(_)) || line.iter().all(u8::is_ascii_whitespace) {
                    EngineFrame::Other
                } else {
                    serde_json::from_slice::<EngineFrame>(&line)?
                };
                let replay_allowance = match &frame {
                    EngineFrame::User { uuid: Some(id), is_replay: true } => {
                        Uuid::parse_str(id).ok().and_then(|id| {
                            if id == initial_id {
                                initial_replay.take()
                            } else {
                                unacknowledged.remove(&id)
                            }
                        })
                    }
                    _ => None,
                };
                if replay_allowance.is_none_or(|allowance| line.len() > allowance) {
                    if line.len() > remaining {
                        return Err(too_large());
                    }
                    consumed += line.len();
                }
                match frame {
                    EngineFrame::ControlRequest { request_id, request } => {
                        let input = stdin.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
                        if let Some(recorder) = recorder
                            && matches!(self.mode, EngineMode::Approval)
                            && request.fixture_approval()
                        {
                            let (card, vote) = recorder.open_approval().await?;
                            let voted = tokio::select! {
                                biased;
                                _ = &mut stop => None,
                                _ = &mut deadline => None,
                                vote = vote => vote.ok(),
                            };
                            let Some(vote) = voted else {
                                recorder.close_approval(card, None).await?;
                                return Ok(EngineEnd::Stopped);
                            };
                            let written = async {
                                let response = request.response_frame(&request_id, Some(vote.decision))?;
                                tokio::select! {
                                    biased;
                                    _ = &mut stop => Ok(false),
                                    _ = &mut deadline => Ok(false),
                                    result = input.write_all(&response) => result.map(|()| true),
                                }
                            }.await;
                            let delivered = matches!(written, Ok(true));
                            let closed = recorder.close_approval(card, delivered.then_some(vote.decision)).await;
                            let _ = vote.delivered.send(delivered && closed.is_ok());
                            closed?;
                            if !written? {
                                return Ok(EngineEnd::Stopped);
                            }
                            line.clear();
                            continue;
                        }
                        let response = request.response_frame(&request_id, None)?;
                        tokio::select! {
                            biased;
                            _ = &mut stop => return Ok(EngineEnd::Stopped),
                            _ = &mut deadline => return Err(io::ErrorKind::TimedOut.into()),
                            result = input.write_all(&response) => result?,
                        }
                    }
                    EngineFrame::Assistant {
                        message,
                        parent_tool_use_id: None,
                    } => {
                        for block in message.content {
                            let Content::Text { text } = block else {
                                continue;
                            };
                            if text.trim().is_empty() {
                                continue;
                            }
                            if !saw_delta {
                                observe(EngineText::Delta(text.clone())).await?;
                            }
                            saw_delta = false;
                            // A committed SQLite write must publish before cancellation can settle the turn.
                            observe(EngineText::Committed(text)).await?;
                            saw_reply = true;
                        }
                    }
                    EngineFrame::StreamEvent {
                        event:
                            StreamEvent::ContentBlockDelta {
                                delta: Delta::TextDelta { text },
                            },
                        parent_tool_use_id: None,
                    } if !text.is_empty() => {
                        saw_delta = true;
                        observe(EngineText::Delta(text)).await?;
                    }
                    EngineFrame::Result {
                        is_error: false,
                        usage,
                        total_cost_usd,
                        queued_turn_count,
                    } => {
                        let result = merge_native_result(reply_result, Completion {
                            usage: usage.map(TurnUsage::from),
                            cost: total_cost_usd,
                        });
                        reply_result = if !unacknowledged.is_empty() || queued_turn_count.unwrap_or(0) > 0 {
                            ReplyResult::Held { result, start_by: Some(Instant::now() + STEER_START_GRACE) }
                        } else {
                            ReplyResult::Finished(result)
                        };
                    }
                    EngineFrame::System { subtype } if subtype == "init" => {
                        if let ReplyResult::Held { start_by, .. } = &mut reply_result {
                            *start_by = None;
                        }
                    }
                    EngineFrame::Result { is_error: true, .. } => {
                        return Err(io::Error::other("fixture engine failed"));
                    }
                    _ => {}
                }
                line.clear();
            }
            let status = tokio::select! {
                biased;
                _ = &mut stop => return Ok(EngineEnd::Stopped),
                _ = &mut deadline => return Err(io::ErrorKind::TimedOut.into()),
                status = child.wait() => status?,
            };
            if status.success()
                && saw_reply
                && let ReplyResult::Finished(completion) | ReplyResult::Held { result: completion, .. } = reply_result
            {
                Ok(EngineEnd::Completed(completion))
            } else {
                Err(io::Error::other(
                    "fixture engine did not complete a text reply",
                ))
            }
        }
        .await;
        match result {
            Ok(end @ EngineEnd::Completed(_)) => Ok(end),
            Ok(EngineEnd::Stopped) => {
                child.kill().await?;
                Ok(EngineEnd::Stopped)
            }
            Err(error) => {
                let _ = child.kill().await;
                Err(error)
            }
        }
    }
}

fn user_frame(text: &str, id: Uuid) -> io::Result<Vec<u8>> {
    let message = json!({
        "type": "user", "message": { "role": "user", "content": text }, "uuid": id.to_string(),
    });
    let mut input = serde_json::to_vec(&message)?;
    input.push(b'\n');
    Ok(input)
}

async fn send(
    State(app): State<TurnRouter>,
    Path(bot): Path<String>,
    request: Request,
) -> Response {
    let peer = if request.extensions().get::<CompanionSend>().is_some() {
        FixturePeer::Companion
    } else {
        match app
            .app
            .desktop
            .authorize_fixture_mutation(request.headers())
        {
            Ok(peer) => peer,
            Err(refusal) => return crate::protocol::refusal_response(refusal),
        }
    };
    let Ok(slot) = app.pending.clone().try_acquire_owned() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "workspace write in progress",
        );
    };
    let raw = match chat_body(request).await {
        Ok(raw) => raw,
        Err(refusal) => return *refusal,
    };
    let Ok(body) = serde_json::from_value::<Send>(raw) else {
        return error(StatusCode::BAD_REQUEST, MESSAGE_BODY_ERROR);
    };
    let text = match send_text(&body.text) {
        Ok(text) => text,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let Ok(follow_up) = FollowUp::parse(body.follow_up.as_ref()) else {
        return error(
            StatusCode::BAD_REQUEST,
            "followUp must be steer, queue or restart",
        );
    };
    let direct_steer = matches!(follow_up, Some(FollowUp::Steer));
    let lease = loop {
        let accepted = app.live.accepted.notified();
        if let Ok(lease) = app.lease.clone().try_lock_owned() {
            break lease;
        }
        if body.send_id.is_none() && follow_up.is_none() {
            break app.lease.clone().lock_owned().await;
        }
        let target = match inspect_send(&app, &bot, &body, text, &peer, !direct_steer).await {
            Ok(target) => target,
            Err(response) => return *response,
        };
        if direct_steer && let Some(response) = live::steer_direct(&app, &target, peer).await {
            return response;
        }
        if let Some(follow_up) = follow_up
            && let Some(response) = live::enqueue(app.clone(), target, follow_up, peer).await
        {
            return response;
        }
        tokio::select! {
            lease = app.lease.clone().lock_owned() => break lease,
            () = accepted => {}
        }
    };
    let target = match inspect_send(&app, &bot, &body, text, &peer, true).await {
        Ok(target) => target,
        Err(response) => return *response,
    };
    match hold_message(&app.app.workspace, &lease, &bot) {
        Ok(Some(message)) => {
            return (
                StatusCode::CONFLICT,
                Json(json!({ "error": message, "code": "bot_held" })),
            )
                .into_response();
        }
        Ok(None) => {}
        Err(_) => {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Bot pause state could not be read",
            );
        }
    }
    start_prepared(app, lease, slot, target).await
}

fn hold_message(
    workspace: &Workspace,
    lease: &WorkspaceLease,
    id: &str,
) -> io::Result<Option<String>> {
    lease.ensure_current()?;
    let root = lease.open_root()?;
    let paused = super::provider_settings::paused_by_person(&root)
        .ok_or_else(|| io::Error::other("could not read bot pause state"))?;
    use super::provider_settings::HoldReason;
    let lookup = paused.lookup();
    let state = workspace.state.lock().expect("workspace lock");
    let Some(bot) = state.snapshot["bots"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|bot| bot["id"] == id)
    else {
        return Ok(None);
    };
    let Some(reason) = lookup.reason(bot) else {
        return Ok(None);
    };
    let name = bot["name"].as_str().unwrap_or(id);
    let message = match reason {
        HoldReason::All => format!(
            "Every bot is paused, so {name} takes no new work. Resume every bot from any bot’s menu in the sidebar."
        ),
        HoldReason::Bot => format!(
            "{name} is paused, so it takes no new work. Resume it from its menu in the sidebar."
        ),
        HoldReason::Department => {
            let department =
                omb_backend::js_data::trim(bot["section"].as_str().unwrap_or_default());
            format!(
                "{name} is paused with the {department} department, so it takes no new work. Resume the department from its menu in the sidebar."
            )
        }
    };
    Ok(Some(message))
}

async fn start_prepared(
    app: TurnRouter,
    lease: OwnedMutexGuard<WorkspaceLease>,
    slot: OwnedSemaphorePermit,
    target: PreparedSend,
) -> Response {
    let (accept, receipt) = oneshot::channel();
    tokio::spawn(async move {
        let _slot = slot;
        let mut accept = Some(accept);
        let response = run(app, lease, target, &mut accept).await;
        if let Some(accept) = accept {
            let _ = accept.send(response);
        }
    });
    receipt.await.unwrap_or_else(|_| failed())
}

async fn inspect_send(
    app: &TurnRouter,
    bot_id: &str,
    body: &Send,
    text: &str,
    peer: &FixturePeer,
    look_up_receipt: bool,
) -> Result<PreparedSend, Box<Response>> {
    let (thread, send_id, target) = {
        let state = app.app.workspace.state.lock().expect("workspace lock");
        let Some(bot) = state.snapshot["bots"]
            .as_array()
            .expect("validated bots")
            .iter()
            .find(|bot| bot["id"] == bot_id)
        else {
            return Err(error(StatusCode::NOT_FOUND, "no such bot").into());
        };
        let current = bot["threadId"].as_str().expect("validated selected thread");
        let tasks = bot["tasks"].as_array().expect("validated task array");
        let companion = matches!(peer, FixturePeer::Companion);
        let thread = match body.thread_id.as_ref() {
            Some(Value::String(thread)) if is_task_id(thread) => thread,
            Some(_) => {
                return Err(error(StatusCode::BAD_REQUEST, "threadId must be a task id").into());
            }
            None => {
                if let Some(response) = unpinned_client_refusal(peer, tasks.len()) {
                    return Err(response.into());
                }
                current
            }
        };
        let send_id = match super::task_writes::parse_send_id(body.send_id.clone()) {
            Ok(key) => key,
            Err(()) => {
                return Err(error(
                    StatusCode::BAD_REQUEST,
                    "sendId must be a client-generated id",
                )
                .into());
            }
        };
        let Some(task) = tasks.iter().find(|task| task["threadId"] == thread) else {
            return Err(if companion {
                error(
                    StatusCode::CONFLICT,
                    "the bot switched tasks before it could receive the message",
                )
            } else {
                error(StatusCode::NOT_FOUND, "no such task")
            }
            .into());
        };
        (thread.to_owned(), send_id, TurnTarget::local(bot_id, task))
    };

    let context = DataContext::parse(body.data_context.as_ref())
        .map_err(|message| error(StatusCode::BAD_REQUEST, message))?;
    if look_up_receipt && let Some(send_id) = &send_id {
        let history = app.history.clone();
        let (lookup_bot, lookup_thread, key) = (
            bot_id.to_owned(),
            thread.clone(),
            send_id.as_str().to_owned(),
        );
        let Ok(Ok(receipt)) =
            tokio::task::spawn_blocking(move || history.receipt(&lookup_bot, &lookup_thread, &key))
                .await
        else {
            return Err(failed().into());
        };
        if let Some(response) = send_receipt(receipt, &thread, text, *peer, SendScope::Bot) {
            return Err(response.into());
        }
    }
    Ok(PreparedSend {
        target: target.ok_or_else(api_thread_refusal)?,
        text: TurnText {
            text: text.to_owned(),
            context,
        },
        send_id,
        edit: None,
    })
}

enum SendScope {
    Bot,
    Room,
}

fn send_receipt(
    receipt: SendReceipt,
    thread: &str,
    text: &str,
    peer: FixturePeer,
    scope: SendScope,
) -> Option<Response> {
    Some(match receipt {
        SendReceipt::Cancelled => error(
            StatusCode::CONFLICT,
            "this queued sendId was cancelled; send a new message to try again",
        ),
        SendReceipt::Accepted(row)
            if row["role"] == "user"
                && row["kind"] == "text"
                && row["text"] == text
                && row.get("replyToId").is_none()
                && (row.get("channelMode").is_none() || row["channelMode"] == "chat") =>
        {
            let mut result = json!({ "ok": true, "threadId": thread, "message": row });
            if matches!(scope, SendScope::Bot) && row["steered"] == true {
                result["steered"] = json!(true);
            }
            (StatusCode::ACCEPTED, Json(result)).into_response()
        }
        SendReceipt::Queued(queued) if queued.visible_to(peer) => {
            if queued.text.text != text || queued.reply_to_id.is_some() {
                return Some(error(
                    StatusCode::CONFLICT,
                    "sendId already belongs to another message",
                ));
            }
            (StatusCode::ACCEPTED, Json(json!({
                "ok": true, "queued": true, "queueId": queued.id, "threadId": thread, "at": queued.at,
            }))).into_response()
        }
        SendReceipt::RoomQueued(_) | SendReceipt::Accepted(_) => error(
            StatusCode::CONFLICT,
            "sendId already belongs to another message",
        ),
        SendReceipt::Queued(_) | SendReceipt::Unavailable => {
            error(StatusCode::CONFLICT, "queue receipt requires Node")
        }
        SendReceipt::New => return None,
    })
}

async fn run(
    app: TurnRouter,
    lease: OwnedMutexGuard<WorkspaceLease>,
    target: PreparedSend,
    accept: &mut Option<oneshot::Sender<Response>>,
) -> Response {
    if app.engine.is_live() || target.edit.is_some() {
        return live::run(app, lease, target, accept).await;
    }
    let PreparedSend {
        target: TurnTarget { bot_id, thread },
        text,
        send_id,
        ..
    } = target;
    let lease = Arc::new(lease);
    app.live.share_batch_read_writer(&lease);
    let Ok(replies) = app.engine.answer(lease.directory(), &text.prompt()).await else {
        return error(StatusCode::BAD_GATEWAY, "fixture engine did not complete");
    };
    tokio::task::spawn_blocking(move || {
        let workspace = app.app.workspace;
        let mut state = workspace.state.lock().expect("workspace lock");
        let Ok((user, answers)) = History::append_turn(
            &lease,
            &thread,
            &text,
            send_id.as_ref().map(DesktopSendId::as_str),
            &replies,
        ) else {
            return failed();
        };
        if let Some(bot) = selected_bot(&mut state, &bot_id, &thread) {
            for row in std::iter::once(&user).chain(&answers) {
                super::projection::append_snapshot(bot, row);
            }
        }
        for message in std::iter::once(&user).chain(&answers) {
            workspace.publish_frame(
                &mut state,
                "message",
                json!({ "threadId": thread, "message": message }),
            );
        }
        super::task_writes::publish_thread_activity_read_state(
            &workspace,
            &mut state,
            &lease,
            &bot_id,
            &thread,
            omb_backend::registry::BotReadChange::ReplyFinished,
        );
        use omb_backend::thread_link::{ThreadLink, last_change_request};
        if let Some(link) = replies
            .iter()
            .rev()
            .find_map(|text| last_change_request(text))
            .and_then(ThreadLink::parse)
        {
            super::task_writes::publish_suggested_link(
                &workspace, &mut state, &lease, &bot_id, &thread, &link,
            );
        }
        (
            StatusCode::ACCEPTED,
            Json(json!({ "ok": true, "threadId": thread, "message": user })),
        )
            .into_response()
    })
    .await
    .unwrap_or_else(|_| failed())
}

fn selected_bot<'a>(
    state: &'a mut super::OrderedState,
    id: &str,
    thread: &str,
) -> Option<&'a mut Value> {
    state.snapshot["bots"]
        .as_array_mut()
        .expect("validated bots")
        .iter_mut()
        .find(|bot| bot["id"] == id && bot["threadId"] == thread)
}

async fn interrupt(
    State(app): State<TurnRouter>,
    Path(bot): Path<String>,
    request: Request,
) -> Response {
    let peer = if request.extensions().get::<CompanionStop>().is_some() {
        FixturePeer::Companion
    } else {
        match app
            .app
            .desktop
            .authorize_fixture_mutation(request.headers())
        {
            Ok(peer) => peer,
            Err(refusal) => return crate::protocol::refusal_response(refusal),
        }
    };
    let body = match interrupt_body(request, 8192).await {
        Ok(body) => body,
        Err(refusal) => return *refusal,
    };
    let (thread, turn) = {
        let state = app.app.workspace.state.lock().expect("workspace lock");
        let Some(stored) = state.snapshot["bots"]
            .as_array()
            .expect("validated bots")
            .iter()
            .find(|candidate| candidate["id"] == bot)
        else {
            return error(StatusCode::NOT_FOUND, "no such bot");
        };
        let tasks = stored["tasks"].as_array().expect("validated task array");
        if body.get("threadId").is_none()
            && let Some(response) = unpinned_client_refusal(&peer, tasks.len())
        {
            return response;
        }
        let (thread, turn) = match interrupt_selection(&body) {
            Ok(selection) => selection,
            Err(message) => return error(StatusCode::BAD_REQUEST, message),
        };
        if let Some(thread) = thread.as_deref()
            && stored["threadId"].as_str() != Some(thread)
            && !tasks.iter().any(|task| task["threadId"] == thread)
        {
            // The fixture has no rooms, routines, or dispatched turns, so an
            // unknown thread is always the switched-task refusal upstream.
            return error(
                StatusCode::CONFLICT,
                "the bot switched tasks before it could be interrupted",
            );
        }
        let thread = thread.unwrap_or_else(|| {
            stored["threadId"]
                .as_str()
                .expect("selected thread")
                .to_owned()
        });
        (thread, turn)
    };
    if let Some(stopped) = app.live.stop(&bot, &thread, turn.as_deref()) {
        return if live::confirmed_stop(stopped).await {
            (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
        } else {
            failed()
        };
    }
    if turn.is_some() {
        return (
            StatusCode::OK,
            Json(json!({ "ok": true, "outcome": "already-stopped" })),
        )
            .into_response();
    }
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

async fn interrupt_body(request: Request, limit: usize) -> Result<Value, Box<Response>> {
    let bytes = axum::body::to_bytes(request.into_body(), limit)
        .await
        .map_err(|_| error(StatusCode::PAYLOAD_TOO_LARGE, "body too large"))?;
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    match serde_json::from_slice(&bytes) {
        Ok(body @ (Value::Object(_) | Value::Null)) => Ok(body),
        Ok(_) => Err(error(StatusCode::BAD_REQUEST, "body must be a JSON object").into()),
        Err(_) => Err(error(StatusCode::BAD_REQUEST, "invalid JSON body").into()),
    }
}

fn interrupt_selection(body: &Value) -> Result<(Option<String>, Option<String>), &'static str> {
    let body = match body {
        Value::Null => return Ok((None, None)),
        Value::Object(body) => body,
        _ => return Err("body must be a JSON object"),
    };
    let thread = match body.get("threadId") {
        None => None,
        Some(Value::String(thread)) if is_task_id(thread) => Some(thread.clone()),
        _ => return Err("threadId must be a task id"),
    };
    let turn = match body.get("turnId") {
        None => None,
        Some(Value::String(turn)) if !turn.is_empty() && turn.encode_utf16().count() <= 200 => {
            Some(turn.clone())
        }
        _ => return Err("turnId must name a turn"),
    };
    Ok((thread, turn))
}

async fn queue_target(
    app: &TurnRouter,
    bot: &str,
    queue: &str,
    request: Request,
) -> Result<(FixturePeer, String), Box<Response>> {
    let peer = if request.extensions().get::<CompanionQueue>().is_some() {
        FixturePeer::Companion
    } else {
        match app
            .app
            .desktop
            .authorize_fixture_mutation(request.headers())
        {
            Ok(peer) => peer,
            Err(refusal) => return Err(crate::protocol::refusal_response(refusal).into()),
        }
    };
    let steer = request.method() == axum::http::Method::POST;
    let Ok(bytes) = axum::body::to_bytes(request.into_body(), 8192).await else {
        return Err(error(StatusCode::PAYLOAD_TOO_LARGE, "body too large").into());
    };
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(body) => body,
            Err(_) => return Err(error(StatusCode::BAD_REQUEST, "invalid JSON body").into()),
        }
    };
    let thread = match body.get("threadId") {
        None => None,
        Some(Value::String(thread)) if is_task_id(thread) => Some(thread.clone()),
        _ => return Err(error(StatusCode::BAD_REQUEST, "threadId must be a task id").into()),
    };
    if !is_task_id(queue) {
        return Err(error(StatusCode::NOT_FOUND, "no such queued message").into());
    }
    let thread = {
        let state = app.app.workspace.state.lock().expect("workspace lock");
        let Some(stored) = state.snapshot["bots"]
            .as_array()
            .expect("validated bots")
            .iter()
            .find(|candidate| candidate["id"] == bot)
        else {
            return Err(error(StatusCode::NOT_FOUND, "no such bot").into());
        };
        let tasks = stored["tasks"].as_array().expect("validated task array");
        if thread.is_none()
            && let Some(refusal) = unpinned_client_refusal(&peer, tasks.len())
        {
            return Err(refusal.into());
        }
        let Ok(thread) = task_thread(stored, thread) else {
            return Err(error(StatusCode::NOT_FOUND, "no such task").into());
        };
        let task = tasks
            .iter()
            .find(|task| task["threadId"] == thread)
            .expect("resolved task");
        if steer && task["botApi"] == true {
            return Err(api_thread_refusal().into());
        }
        thread
    };
    if matches!(peer, FixturePeer::Companion) && !companion_queue_id(queue) {
        return Err(
            crate::protocol::refusal_response(crate::desktop::Refusal::InvalidCompanion).into(),
        );
    }
    Ok((peer, thread))
}

async fn cancel_queued(
    State(app): State<TurnRouter>,
    Path((bot, queue)): Path<(String, String)>,
    request: Request,
) -> Response {
    let (peer, thread) = match queue_target(&app, &bot, &queue, request).await {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Ok(slot) = app.pending.clone().try_acquire_owned() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "workspace write in progress",
        );
    };
    let lease = loop {
        let accepted = app.live.accepted.notified();
        if let Ok(lease) = app.lease.clone().try_lock_owned() {
            break lease;
        }
        let (router, bot, thread, queue) =
            (app.clone(), bot.clone(), thread.clone(), queue.clone());
        match tokio::task::spawn_blocking(move || {
            live::cancel(&router, &bot, &thread, &queue, peer)
        })
        .await
        {
            Ok(Some(response)) => return response,
            Ok(None) => {}
            Err(_) => return failed(),
        }
        tokio::select! {
            lease = app.lease.clone().lock_owned() => break lease,
            () = accepted => {}
        }
    };
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        cancel_followup(&app, &lease, &bot, &thread, &queue, peer)
    })
    .await
    .unwrap_or_else(|_| failed())
}

fn cancel_followup(
    app: &TurnRouter,
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    queue: &str,
    peer: FixturePeer,
) -> Response {
    match History::cancel_followup(lease, bot, thread, queue, peer) {
        Ok(QueueCancellation::Removed) => {}
        Ok(QueueCancellation::Missing) => {
            return error(StatusCode::NOT_FOUND, "no such queued message");
        }
        Ok(QueueCancellation::Private) => {
            return crate::protocol::refusal_response(crate::desktop::Refusal::InvalidCompanion);
        }
        Err(_) => return failed(),
    }
    change_queue(app, thread, |items| {
        items.retain(|item| item["queueId"] != queue)
    });
    Json(json!({ "ok": true })).into_response()
}

fn change_queue(app: &TurnRouter, thread: &str, change: impl FnOnce(&mut Vec<Value>)) {
    let workspace = &app.app.workspace;
    let mut state = workspace.state.lock().expect("workspace lock");
    let queues = state
        .snapshot
        .get_mut("botQueuedMessages")
        .expect("validated queues");
    let before = companion_queues(queues);
    let map = queues.as_object_mut().expect("validated queues");
    let entry = map.entry(thread).or_insert_with(|| json!([]));
    let items = entry.as_array_mut().expect("validated queue");
    change(items);
    if items.is_empty() {
        map.remove(thread);
    }
    let desktop = json!({ "queues": queues });
    let companion = companion_queues(queues);
    workspace.publish_frame_to(
        &mut state,
        "bot.queued",
        desktop,
        (before != companion).then(|| json!({ "queues": companion })),
    );
}

fn send_text(text: &Option<Value>) -> Result<&str, &'static str> {
    let raw = match text {
        None | Some(Value::Null) => "",
        Some(Value::String(text)) => text.as_str(),
        Some(_) => return Err("text must be a string"),
    };
    typed_text(raw)
}

async fn steer_queued(
    State(app): State<TurnRouter>,
    Path((bot, queue)): Path<(String, String)>,
    request: Request,
) -> Response {
    let (peer, thread) = match queue_target(&app, &bot, &queue, request).await {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Ok(_slot) = app.pending.clone().try_acquire_owned() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "workspace write in progress",
        );
    };
    live::steer(&app, &bot, &thread, &queue, peer).await
}

pub(super) fn task_thread(stored: &Value, thread: Option<String>) -> Result<String, ()> {
    let current = stored["threadId"]
        .as_str()
        .expect("validated selected thread");
    let thread = thread.as_deref().unwrap_or(current);
    if !stored["tasks"]
        .as_array()
        .expect("validated task array")
        .iter()
        .any(|task| task["threadId"] == thread)
    {
        return Err(());
    }
    Ok(thread.to_owned())
}

async fn context_breakdown(
    State(app): State<TurnRouter>,
    Path(bot): Path<String>,
    request: Request,
) -> Response {
    if let Err(refusal) = app.app.desktop.authorize_fixture_write(request.headers()) {
        return crate::protocol::refusal_response(refusal);
    }
    let Ok(bytes) = axum::body::to_bytes(request.into_body(), 8192).await else {
        return error(StatusCode::PAYLOAD_TOO_LARGE, "body too large");
    };
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(body) => body,
            Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON body"),
        }
    };
    let thread = match body.get("threadId") {
        None | Some(Value::Null) => None,
        Some(Value::String(thread)) if is_task_id(thread) => Some(thread.clone()),
        _ => return error(StatusCode::BAD_REQUEST, "threadId must be a task id"),
    };
    let state = app.app.workspace.state.lock().expect("workspace lock");
    let Some(stored) = state.snapshot["bots"]
        .as_array()
        .expect("validated bots")
        .iter()
        .find(|candidate| candidate["id"] == bot)
    else {
        return error(StatusCode::NOT_FOUND, "no such bot");
    };
    let resolved = match task_thread(stored, thread) {
        Ok(thread) => thread,
        Err(()) => return error(StatusCode::NOT_FOUND, "no such task"),
    };
    // The fixture runs no compaction and keeps no engine sessions, so the
    // conversation is never stale yet no adapter exists to break it down.
    (
        StatusCode::OK,
        Json(json!({ "threadId": resolved, "breakdown": Value::Null })),
    )
        .into_response()
}

pub(super) fn typed_text(raw: &str) -> Result<&str, &'static str> {
    if raw.contains('\0') {
        return Err("text must not contain a null byte");
    }
    let text = raw.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'));
    if text.is_empty() {
        return Err("text required");
    }
    Ok(text)
}

fn error(status: StatusCode, text: &'static str) -> Response {
    (status, Json(json!({ "error": text }))).into_response()
}

fn failed() -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "couldn't save that conversation",
    )
}

pub(super) fn router(
    app: FixtureRouter,
    audit: Arc<Audit>,
    lease: Arc<Mutex<WorkspaceLease>>,
    pending: Arc<Semaphore>,
    history: Arc<History>,
    live: Arc<TurnSlot>,
) -> io::Result<Router> {
    let Some(node) = std::env::var_os("OMB_CONTRACT_ENGINE_NODE").map(PathBuf::from) else {
        return Ok(Router::new());
    };
    if !node.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "fixture engine requires an absolute Node path",
        ));
    }
    let replies = match std::env::var("FAKE_CLAUDE_REPLIES") {
        Ok(script) if !script.is_empty() && script.len() <= 16 * 1024 => script,
        Err(std::env::VarError::NotPresent) => {
            let reply = std::env::var("OMB_CONTRACT_ENGINE_REPLY").map_err(io::Error::other)?;
            if reply.is_empty() || reply.len() > 8192 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid fixture engine reply length",
                ));
            }
            json!([reply]).to_string()
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid fixture engine script",
            ));
        }
    };
    let gate = |name| -> io::Result<Option<PathBuf>> {
        let path = std::env::var_os(name).map(PathBuf::from);
        if path.as_ref().is_some_and(|gate| !gate.is_absolute()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "fixture engine gate must be absolute",
            ));
        }
        Ok(path)
    };
    let mode = match (
        gate("FAKE_CLAUDE_SLOW_FINISH_GATE")?,
        gate("FAKE_CLAUDE_LATE_STEER_GATE")?,
    ) {
        (Some(release), Some(continuation)) => EngineMode::LateSteer {
            release,
            continuation,
        },
        (Some(release), None) => EngineMode::Slow(release),
        (None, None) => match gate("FAKE_CLAUDE_RELEASE")? {
            Some(release) => {
                let delta = std::env::var("FAKE_CLAUDE_HANG_DELTA").ok();
                if delta.as_ref().is_some_and(|delta| delta.len() > 8192) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "fixture engine delta is too large",
                    ));
                }
                EngineMode::Hang { release, delta }
            }
            None if std::env::var("OMB_CONTRACT_APPROVAL").as_deref() == Ok("1") => {
                EngineMode::Approval
            }
            None => EngineMode::Happy,
        },
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "fixture continuation requires both gates",
            ));
        }
    };
    let engine = Arc::new(Engine {
        node,
        replies,
        mode,
    });
    let router = TurnRouter {
        app,
        audit,
        lease,
        pending,
        history,
        engine,
        live,
        room_control: Default::default(),
    };
    live::start_restored(&router)?;
    room::start_restored(&router)?;
    Ok(Router::new()
        .route(
            "/api/bots/{id}/messages",
            post(send).layer(DefaultBodyLimit::max(DATA_MESSAGE_BODY_LIMIT)),
        )
        .route(
            "/api/groups/{id}/messages",
            post(room::send).layer(DefaultBodyLimit::max(DATA_MESSAGE_BODY_LIMIT)),
        )
        .route("/api/groups/{id}/interrupt", post(room::interrupt))
        .route(
            "/api/groups/{id}/queue/{queue}",
            delete(room::cancel_queued),
        )
        .route("/api/groups/{id}/queue/{queue}/steer", post(room::steer))
        .route("/api/bots/{id}/interrupt", post(interrupt))
        .route(
            "/api/bots/{id}/messages/{message}/edit",
            post(edit::edit).layer(DefaultBodyLimit::max(DATA_MESSAGE_BODY_LIMIT)),
        )
        .route(
            "/api/bots/{id}/respond",
            post(live::respond).layer(DefaultBodyLimit::max(8192)),
        )
        .route(
            "/api/threads/{id}/respond",
            post(live::respond_in_thread).layer(DefaultBodyLimit::max(8192)),
        )
        .route("/api/bots/{id}/queue/{queue}", delete(cancel_queued))
        .route("/api/bots/{id}/queue/{queue}/steer", post(steer_queued))
        .route("/api/bots/{id}/context", post(context_breakdown))
        .with_state(router))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fake_engine_turn_returns_the_scripted_reply() {
        // The fixture router only accepts an absolute Node path, so resolve
        // one the same way a launcher would instead of relying on lookup.
        let node = std::env::var_os("PATH")
            .and_then(|paths| {
                std::env::split_paths(&paths)
                    .map(|dir| dir.join("node"))
                    .find(|candidate| candidate.is_file())
            })
            .expect("node on PATH");
        let home = tempfile::tempdir().expect("engine home");
        let engine = Engine {
            node,
            replies: json!(["hello from the engine"]).to_string(),
            mode: EngineMode::Happy,
        };
        let reply = engine
            .answer(home.path(), "hi")
            .await
            .expect("engine turn completes");
        assert_eq!(reply, ["hello from the engine"]);
    }

    #[test]
    fn interrupt_body_matches_the_upstream_stop_refusals() {
        assert_eq!(interrupt_selection(&Value::Null), Ok((None, None)));
        assert_eq!(interrupt_selection(&json!({})), Ok((None, None)));
        assert_eq!(
            interrupt_selection(&json!({ "threadId": "task-1", "turnId": "turn-9" })),
            Ok((Some("task-1".to_owned()), Some("turn-9".to_owned())))
        );
        assert_eq!(
            interrupt_selection(&json!({ "turnId": "x".repeat(200) })),
            Ok((None, Some("x".repeat(200))))
        );
        for raw in [
            json!([]),
            json!("stop"),
            json!(7),
            json!(true),
            json!({ "threadId": "" }),
            json!({ "threadId": "has space" }),
            json!({ "threadId": "task/1" }),
            json!({ "threadId": 7 }),
            json!({ "threadId": null }),
            json!({ "turnId": null }),
            json!({ "turnId": "" }),
            json!({ "turnId": "x".repeat(201) }),
            json!({ "turnId": 7 }),
            json!({ "turnId": true }),
        ] {
            let expected = if raw.is_object() && raw.get("threadId").is_some() {
                "threadId must be a task id"
            } else if raw.is_object() {
                "turnId must name a turn"
            } else {
                "body must be a JSON object"
            };
            assert_eq!(interrupt_selection(&raw), Err(expected), "reject {raw}");
        }
    }

    struct Fixture {
        app: TurnRouter,
        bot: String,
        active: String,
        token: String,
        _root: tempfile::TempDir,
    }

    async fn fixture() -> Fixture {
        use crate::desktop::Desktop;

        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join("data");
        std::fs::create_dir(&dir).expect("data dir");
        let seed = std::process::Command::new("node")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").expect("PATH"))
            .env("HOME", &dir)
            .env("OMB_DATA_DIR", &dir)
            .env("OMB_THREAD_ROWS", "off")
            .arg(crate::test_upstream::root().join("backend/rust/tests/fixtures/task-rollback.mjs"))
            .arg(&dir)
            .args(["seed-http", "0123456789abcdef0123456789abcdef"])
            .output()
            .expect("node seed");
        assert!(
            seed.status.success(),
            "seed failed: {}",
            String::from_utf8_lossy(&seed.stderr)
        );
        let seed: Value = serde_json::from_str(
            std::str::from_utf8(&seed.stdout)
                .expect("utf8")
                .lines()
                .last()
                .expect("seed line"),
        )
        .expect("seed json");
        let bot = seed["bot"].as_str().expect("bot id").to_owned();
        let active = seed["active"].as_str().expect("active thread").to_owned();
        let token = "a".repeat(43);

        let node = std::env::var_os("PATH")
            .and_then(|paths| {
                std::env::split_paths(&paths)
                    .map(|dir| dir.join("node"))
                    .find(|candidate| candidate.is_file())
            })
            .expect("node on PATH");
        let lease = omb_backend::workspace_lease::WorkspaceLease::acquire(&dir).expect("lease");
        let history = std::sync::Arc::new(History::open(&lease).expect("history"));
        let (fixture, _) = super::super::projection::load(&lease, &history).expect("projection");
        let audit = Arc::new(Audit::open(&lease).expect("audit"));
        let app = TurnRouter {
            app: super::super::FixtureRouter {
                desktop: std::sync::Arc::new(Desktop::for_fixture_test(
                    <[u8; 43]>::try_from(token.as_bytes()).expect("43-byte token"),
                )),
                workspace: std::sync::Arc::new(super::super::Workspace::from_fixture(fixture)),
                stopping: tokio::sync::watch::channel(()).1,
                snapshot_history: None,
            },
            audit,
            lease: std::sync::Arc::new(tokio::sync::Mutex::new(lease)),
            pending: std::sync::Arc::new(tokio::sync::Semaphore::new(16)),
            history,
            live: Arc::default(),
            room_control: Default::default(),
            engine: std::sync::Arc::new(Engine {
                node,
                replies: json!(["unused"]).to_string(),
                mode: EngineMode::Happy,
            }),
        };
        Fixture {
            app,
            bot,
            active,
            token,
            _root: root,
        }
    }

    async fn interrupt_call(app: &TurnRouter, bot: &str, token: &str, body: &[u8]) -> (u16, Value) {
        let request = Request::builder()
            .method("POST")
            .uri(format!("/api/bots/{bot}/interrupt"))
            .header("host", "127.0.0.1:9")
            .header("x-openmausbot-desktop-owner", token)
            .body(axum::body::Body::from(body.to_vec()))
            .expect("request");
        let response = interrupt(State(app.clone()), Path(bot.to_owned()), request).await;
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("body");
        (status, serde_json::from_slice(&bytes).expect("json body"))
    }

    #[tokio::test]
    async fn interrupt_settles_an_idle_thread_without_a_live_turn() {
        let Fixture {
            app,
            bot,
            active,
            token,
            _root: _,
        } = fixture().await;
        assert_eq!(
            interrupt_call(&app, "missing-bot", &token, b"{}").await,
            (404, json!({ "error": "no such bot" }))
        );
        assert_eq!(
            interrupt_call(&app, &bot, &token, br#"{"threadId":"missing-task"}"#).await,
            (
                409,
                json!({ "error": "the bot switched tasks before it could be interrupted" })
            )
        );
        assert_eq!(
            interrupt_call(&app, &bot, &token, b"{invalid}").await,
            (400, json!({ "error": "invalid JSON body" }))
        );
        assert_eq!(
            interrupt_call(&app, &bot, &token, br#"{"threadId":"bad id"}"#).await,
            (400, json!({ "error": "threadId must be a task id" }))
        );
        assert_eq!(
            interrupt_call(&app, &bot, &token, br#"{"turnId":""}"#).await,
            (400, json!({ "error": "turnId must name a turn" }))
        );
        assert_eq!(
            interrupt_call(&app, &bot, "b".repeat(43).as_str(), b"{}")
                .await
                .0,
            403
        );
        let idle = format!(r#"{{"threadId":{active:?},"turnId":"turn-1"}}"#);
        assert_eq!(
            interrupt_call(&app, &bot, &token, idle.as_bytes()).await,
            (200, json!({ "ok": true, "outcome": "already-stopped" }))
        );
        assert_eq!(
            interrupt_call(&app, &bot, &token, b"").await,
            (200, json!({ "ok": true }))
        );
        assert_eq!(
            interrupt_call(
                &app,
                &bot,
                &token,
                format!(r#"{{"threadId":{active:?}}}"#).as_bytes()
            )
            .await,
            (200, json!({ "ok": true }))
        );
    }

    #[tokio::test]
    async fn cancelling_without_a_queue_reports_no_queued_message() {
        let Fixture {
            _root,
            app,
            bot,
            active,
            token,
        } = fixture().await;

        async fn call(
            app: &TurnRouter,
            bot: &str,
            queue: &str,
            token: &str,
            body: &[u8],
        ) -> (u16, Value) {
            let request = Request::builder()
                .method("DELETE")
                .uri(format!("/api/bots/{bot}/queue/{queue}"))
                .header("host", "127.0.0.1:9")
                .header("x-openmausbot-desktop-owner", token)
                .body(axum::body::Body::from(body.to_vec()))
                .expect("request");
            let response = cancel_queued(
                State(app.clone()),
                Path((bot.to_owned(), queue.to_owned())),
                request,
            )
            .await;
            let status = response.status().as_u16();
            let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .expect("body");
            (status, serde_json::from_slice(&bytes).expect("json body"))
        }

        assert_eq!(
            call(&app, "missing-bot", "queue-1", &token, b"{}").await,
            (404, json!({ "error": "no such bot" }))
        );
        assert_eq!(
            call(&app, &bot, "queue-1", &token, br#"{"threadId":"bad id"}"#).await,
            (400, json!({ "error": "threadId must be a task id" }))
        );
        assert_eq!(
            call(
                &app,
                &bot,
                "queue-1",
                &token,
                br#"{"threadId":"missing-task"}"#
            )
            .await,
            (404, json!({ "error": "no such task" }))
        );
        assert_eq!(
            call(&app, &bot, "queue-1", "b".repeat(43).as_str(), b"{}")
                .await
                .0,
            403
        );
        assert_eq!(
            call(&app, &bot, "queue-1", &token, b"{invalid}").await,
            (400, json!({ "error": "invalid JSON body" }))
        );
        for body in [
            format!(r#"{{"threadId":{active:?}}}"#).into_bytes(),
            b"{}".to_vec(),
            b"".to_vec(),
        ] {
            assert_eq!(
                call(&app, &bot, "queue-1", &token, &body).await,
                (404, json!({ "error": "no such queued message" })),
                "cancel {body:?}"
            );
        }
        assert_eq!(
            call(&app, &bot, "not%20a%20queue", &token, b"{}").await,
            (404, json!({ "error": "no such queued message" }))
        );
    }

    #[tokio::test]
    async fn context_reports_a_null_breakdown_for_a_fresh_thread() {
        let Fixture {
            app,
            bot,
            active,
            token,
            _root: _,
        } = fixture().await;

        async fn call(app: &TurnRouter, bot: &str, token: &str, body: &[u8]) -> (u16, Value) {
            let request = Request::builder()
                .method("POST")
                .uri(format!("/api/bots/{bot}/context"))
                .header("host", "127.0.0.1:9")
                .header("x-openmausbot-desktop-owner", token)
                .body(axum::body::Body::from(body.to_vec()))
                .expect("request");
            let response =
                context_breakdown(State(app.clone()), Path(bot.to_owned()), request).await;
            let status = response.status().as_u16();
            let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .expect("body");
            (status, serde_json::from_slice(&bytes).expect("json body"))
        }

        assert_eq!(
            call(&app, "missing-bot", &token, b"{}").await,
            (404, json!({ "error": "no such bot" }))
        );
        assert_eq!(
            call(&app, &bot, &token, br#"{"threadId":"bad id"}"#).await,
            (400, json!({ "error": "threadId must be a task id" }))
        );
        assert_eq!(
            call(&app, &bot, &token, br#"{"threadId":"missing-task"}"#).await,
            (404, json!({ "error": "no such task" }))
        );
        assert_eq!(
            call(&app, &bot, "b".repeat(43).as_str(), b"{}").await.0,
            403
        );
        assert_eq!(
            call(&app, &bot, &token, b"{invalid}").await,
            (400, json!({ "error": "invalid JSON body" }))
        );
        assert_eq!(
            call(&app, &bot, &token, b"").await,
            (200, json!({ "threadId": active, "breakdown": Value::Null }))
        );
    }

    #[tokio::test]
    async fn steering_without_a_queue_reports_no_queued_message() {
        let Fixture {
            app,
            bot,
            active,
            token,
            _root: _,
        } = fixture().await;

        async fn call(
            app: &TurnRouter,
            bot: &str,
            queue: &str,
            token: &str,
            body: &[u8],
        ) -> (u16, Value) {
            let request = Request::builder()
                .method("POST")
                .uri(format!("/api/bots/{bot}/queue/{queue}/steer"))
                .header("host", "127.0.0.1:9")
                .header("x-openmausbot-desktop-owner", token)
                .body(axum::body::Body::from(body.to_vec()))
                .expect("request");
            let response = steer_queued(
                State(app.clone()),
                Path((bot.to_owned(), queue.to_owned())),
                request,
            )
            .await;
            let status = response.status().as_u16();
            let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .expect("body");
            (status, serde_json::from_slice(&bytes).expect("json body"))
        }

        assert_eq!(
            call(&app, "missing-bot", "queue-1", &token, b"{}").await,
            (404, json!({ "error": "no such bot" }))
        );
        assert_eq!(
            call(&app, &bot, "queue-1", &token, br#"{"threadId":"bad id"}"#).await,
            (400, json!({ "error": "threadId must be a task id" }))
        );
        assert_eq!(
            call(
                &app,
                &bot,
                "queue-1",
                &token,
                br#"{"threadId":"missing-task"}"#
            )
            .await,
            (404, json!({ "error": "no such task" }))
        );
        assert_eq!(
            call(&app, &bot, "queue-1", "b".repeat(43).as_str(), b"{}")
                .await
                .0,
            403
        );
        for body in [
            format!(r#"{{"threadId":{active:?}}}"#).into_bytes(),
            b"{}".to_vec(),
            b"".to_vec(),
        ] {
            assert_eq!(
                call(&app, &bot, "queue-1", &token, &body).await,
                (404, json!({ "error": "no such queued message" })),
                "steer {body:?}"
            );
        }
    }

    #[test]
    fn send_text_matches_the_upstream_text_refusal() {
        fn body(raw: &str) -> Send {
            serde_json::from_str(raw).expect("send body")
        }
        fn text(raw: &str) -> Option<Value> {
            body(raw).text
        }
        assert_eq!(send_text(&text(r#"{"text":"hi"}"#)), Ok("hi"));
        assert_eq!(send_text(&text(r#"{}"#)), Err("text required"));
        assert_eq!(send_text(&text(r#"{"text":null}"#)), Err("text required"));
        assert_eq!(send_text(&text(r#"{"text":""}"#)), Err("text required"));
        assert_eq!(send_text(&text(r#"{"text":"   "}"#)), Err("text required"));
        assert_eq!(
            send_text(&text(r#"{"text":123}"#)),
            Err("text must be a string")
        );
        assert_eq!(
            send_text(&text(r#"{"text":true}"#)),
            Err("text must be a string")
        );
        assert_eq!(
            send_text(&text(r#"{"text":[]}"#)),
            Err("text must be a string")
        );
        assert_eq!(
            send_text(&text(r#"{"text":"null\u0000byte"}"#)),
            Err("text must not contain a null byte")
        );
    }

    #[test]
    fn typed_text_matches_the_upstream_message_refusal() {
        assert_eq!(typed_text("  Fixture chat  ").unwrap(), "Fixture chat");
        assert_eq!(typed_text("hello"), Ok("hello"));
        assert_eq!(typed_text("   "), Err("text required"));
        assert_eq!(typed_text(""), Err("text required"));
        assert_eq!(
            typed_text("null\0byte"),
            Err("text must not contain a null byte")
        );
    }
}
