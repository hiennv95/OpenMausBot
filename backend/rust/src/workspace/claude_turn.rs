use super::claude_dispatch::asks::{Asked, EngineReplies, EngineReply};
#[cfg(feature = "contract-fixture")]
use super::fixture_turn::{EngineSteering, fixture_approval, fixture_reply, live};
use super::history::{Completion, TurnUsage};
use futures_util::stream::{FuturesUnordered, StreamExt};
use omb_backend::engine::claude_stream::EngineControl;
use omb_backend::engine::claude_stream::{ClaudeUsage, Content, Delta, EngineFrame, StreamEvent};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    io,
    pin::Pin,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime},
};
#[cfg(any(test, feature = "contract-fixture"))]
use tokio::process::Command;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    sync::{Notify, mpsc, oneshot, watch},
    time::{Instant, sleep_until},
};
use uuid::Uuid;

const REPLAY_ENVELOPE_ALLOWANCE: usize = 256;
const MAX_ENGINE_LINE: usize = 16 * 1024 * 1024;
const HELD_USER_FRAME: usize = 4 * 1024 * 1024;
const RETAINED_LINE: usize = 64 * 1024;
const FRAME_TAIL: usize = 1024;
// Claude Code 2.1.332 writes `type` first in every stream-json frame, and its `user`
// frames echo each tool result whole, image and file bytes included.
const USER_FRAME: &[u8] = br#"{"type":"user","#;
// Claude Code 2.1.282 can report zero queued turns before picking up a steer.
const STEER_START_GRACE: Duration = Duration::from_secs(2);
pub(super) const MAX_UNACKNOWLEDGED_STEERS: usize = 32;

pub(super) enum SteerWrite {
    NoFrame,
    Sent { id: Uuid, bytes: usize },
    CloseInput,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Delivery {
    Refused,
    Sent,
    Indeterminate,
}

pub(super) fn user_frame(text: &str, id: Uuid) -> io::Result<Vec<u8>> {
    let message = json!({
        "type": "user", "message": { "role": "user", "content": text }, "uuid": id.to_string(),
    });
    let mut input = serde_json::to_vec(&message)?;
    input.push(b'\n');
    Ok(input)
}

pub(super) async fn write_frame(
    input: &mut (impl tokio::io::AsyncWrite + Unpin),
    frame: &[u8],
    deadline: Instant,
) -> Delivery {
    let mut sent = 0;
    while sent < frame.len() {
        match tokio::time::timeout_at(deadline, input.write(&frame[sent..])).await {
            Ok(Ok(n)) if n != 0 => sent += n,
            _ if sent == 0 => return Delivery::Refused,
            _ => return Delivery::Indeterminate,
        }
    }
    Delivery::Sent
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

pub(super) enum EngineText {
    Delta(String),
    Committed(String),
}

pub(super) enum EngineEnd {
    Completed(Completion),
    /// The cost the engine reported for the stopped turn, when it answered the interrupt.
    Stopped(Option<f64>),
}

#[derive(Debug)]
pub(super) struct ClaudeSignedOut;

impl std::fmt::Display for ClaudeSignedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Claude sign-in is required")
    }
}

impl std::error::Error for ClaudeSignedOut {}

#[derive(Debug)]
pub(super) struct ClaudeResultFailure {
    pub completion: Completion,
    pub stop_reason: Option<String>,
}

impl std::fmt::Display for ClaudeResultFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Claude engine failed")
    }
}

impl std::error::Error for ClaudeResultFailure {}

#[derive(Debug)]
pub(super) struct ClaudeCleanupFailure(io::Error);

impl std::fmt::Display for ClaudeCleanupFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "could not reap Claude: {}", self.0)
    }
}

impl std::error::Error for ClaudeCleanupFailure {}

fn cleanup_failure(cause: io::Error) -> io::Error {
    io::Error::new(cause.kind(), ClaudeCleanupFailure(cause))
}

fn response_frame(request: EngineControl, id: &str, reply: Option<Value>) -> io::Result<Vec<u8>> {
    if id.is_empty() || id.len() > 256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid engine control request ID",
        ));
    }
    let response = match request {
        EngineControl::CanUseTool { tool_use_id, .. } => {
            let mut reply = reply.unwrap_or_else(
                || json!({ "behavior": "deny", "message": "Tool approval is unavailable." }),
            );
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
        EngineControl::McpMessage { .. } | EngineControl::Unsupported => {
            json!({ "subtype": "error", "request_id": id, "error": "unsupported engine control request" })
        }
    };
    let mut line =
        serde_json::to_vec(&json!({ "type": "control_response", "response": response }))?;
    line.push(b'\n');
    Ok(line)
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

#[derive(Default)]
pub(super) struct TurnHooks<'a> {
    #[cfg(feature = "contract-fixture")]
    pub(super) steering: Option<EngineSteering>,
    #[cfg(feature = "contract-fixture")]
    pub(super) recorder: Option<&'a std::sync::Arc<live::Recorder>>,
    pub(super) direct: Option<super::claude_dispatch::steer::Steering>,
    pub(super) asks: Option<&'a super::claude_dispatch::asks::Asks>,
}

impl<'a> TurnHooks<'a> {
    pub(super) fn dispatch(
        asks: &'a super::claude_dispatch::asks::Asks,
        direct: super::claude_dispatch::steer::Steering,
    ) -> Self {
        Self {
            direct: Some(direct),
            #[cfg(feature = "contract-fixture")]
            steering: None,
            #[cfg(feature = "contract-fixture")]
            recorder: None,
            asks: Some(asks),
        }
    }
}

pub(super) struct EngineInput<P> {
    pub bytes: Vec<u8>,
    pub message_id: Option<Uuid>,
    pub timeout: Duration,
    pub output_max: usize,
    pub persist_session: P,
}

pub(super) enum PreparedTurnCheck {
    BeforeSpawn,
    BeforeCursorWrite,
}

pub(super) struct PreparedTurnLimits {
    timeout: Duration,
    output_max: usize,
    watchdog: Option<ClaudeWatchdog>,
}

type CommandCpuRead = fn(u32, SystemTime) -> Pin<Box<dyn Future<Output = Option<u64>> + Send>>;

struct ClaudeWatchdog {
    inactivity: Duration,
    tool: Duration,
    exit: Duration,
    check: Duration,
    command_cpu: CommandCpuRead,
}

impl ClaudeWatchdog {
    fn silence(&self, running_tools: &RunningTools) -> Duration {
        if running_tools.is_empty() {
            self.inactivity
        } else {
            self.tool
        }
    }
}

#[derive(Default)]
struct SkippedFrame {
    replay: bool,
    uuid: Option<Uuid>,
}

impl SkippedFrame {
    fn scan(&mut self, bytes: &[u8]) {
        const REPLAY: &[u8] = br#""isReplay":true"#;
        const UUID: &[u8] = br#""uuid":""#;
        let find = |needle: &[u8]| {
            bytes
                .windows(needle.len())
                .position(|window| window == needle)
        };
        self.replay |= find(REPLAY).is_some();
        if let Some(at) = find(UUID).map(|at| at + UUID.len())
            && let Some(id) = bytes.get(at..at + 36)
            && let Some(id) = std::str::from_utf8(id)
                .ok()
                .and_then(|id| Uuid::parse_str(id).ok())
        {
            self.uuid = Some(id);
        }
    }
}

fn acknowledge_skipped_replay(
    frame: &SkippedFrame,
    initial_id: Option<Uuid>,
    initial_replay: &mut Option<usize>,
    unacknowledged: &mut HashMap<Uuid, usize>,
) {
    if let (true, Some(id)) = (frame.replay, frame.uuid) {
        if Some(id) == initial_id {
            initial_replay.take();
        } else {
            unacknowledged.remove(&id);
        }
    }
}

fn end_echoed_tools(head: &[u8], running: &mut RunningTools) {
    const KEY: &[u8] = br#""tool_use_id":""#;
    let head = &head[..head.len().min(RETAINED_LINE)];
    for start in head
        .windows(KEY.len())
        .enumerate()
        .filter_map(|(at, window)| (window == KEY).then_some(at + KEY.len()))
    {
        if let Some(length) = head[start..].iter().position(|&byte| byte == b'"')
            && let Ok(id) = std::str::from_utf8(&head[start..start + length])
        {
            running.remove(id);
        }
    }
}

fn read_command_cpu(
    engine: u32,
    since: SystemTime,
) -> Pin<Box<dyn Future<Output = Option<u64>> + Send>> {
    Box::pin(omb_backend::engine::probe_process::command_cpu_ms(
        engine, since,
    ))
}

type RunningTools = HashMap<String, Option<SystemTime>>;

fn oldest_command(running: &RunningTools) -> Option<SystemTime> {
    running.values().flatten().min().copied()
}

#[derive(Default)]
struct CommandCpu(Option<(SystemTime, Option<u64>)>);

impl CommandCpu {
    fn gained(&mut self, since: SystemTime, read: Option<u64>) -> bool {
        let previous = self
            .0
            .filter(|(last, _)| *last == since)
            .and_then(|(_, ms)| ms);
        self.0 = Some((since, read.or(previous)));
        read.zip(previous)
            .is_some_and(|(read, previous)| read != previous)
    }
}

fn shell_commands(line: &[u8]) -> HashSet<String> {
    let frame = serde_json::from_slice::<Value>(line).unwrap_or_default();
    frame["message"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| {
            block["type"] == "tool_use"
                && block["input"]["command"]
                    .as_str()
                    .is_some_and(|command| !command.trim().is_empty())
        })
        .filter_map(|block| block["id"].as_str().map(str::to_owned))
        .collect()
}

fn track_tools(frame: &EngineFrame, line: &[u8], running: &mut RunningTools) {
    match frame {
        EngineFrame::Assistant {
            message,
            parent_tool_use_id: None,
            ..
        } => {
            let mut commands = None;
            for block in &message.content {
                if let Content::ToolUse { id } = block {
                    let commands = commands.get_or_insert_with(|| shell_commands(line));
                    running.insert(id.clone(), commands.contains(id).then(SystemTime::now));
                }
            }
        }
        EngineFrame::User {
            is_replay: false,
            message: Some(message),
            ..
        } => {
            for block in message["content"].as_array().into_iter().flatten() {
                if block["type"] == "tool_result"
                    && let Some(id) = block["tool_use_id"].as_str()
                {
                    running.remove(id);
                }
            }
        }
        _ => {}
    }
}

impl PreparedTurnLimits {
    pub(super) const PRODUCTION: Self = Self {
        timeout: Duration::from_secs(20 * 60),
        output_max: usize::MAX,
        watchdog: Some(ClaudeWatchdog {
            inactivity: Duration::from_secs(20 * 60),
            tool: Duration::from_secs(2 * 60 * 60),
            exit: Duration::from_secs(2 * 60),
            check: Duration::from_secs(60),
            command_cpu: read_command_cpu,
        }),
    };
}

pub(super) async fn run_prepared<F: Future<Output = io::Result<()>>>(
    launch: omb_backend::engine::claude_invocation::PreparedLaunch<'_>,
    lease: &tokio::sync::Mutex<omb_backend::workspace_lease::WorkspaceLease>,
    validate: impl Fn(
        &omb_backend::workspace_lease::WorkspaceLease,
        PreparedTurnCheck,
    ) -> io::Result<()>,
    limits: PreparedTurnLimits,
    (stop, hooks): (impl Future<Output = ()>, TurnHooks<'_>),
    lifecycle: (
        impl FnOnce(
            &omb_backend::workspace_lease::WorkspaceLease,
            Option<omb_backend::engine::probe_process::RunnerGroup>,
        ) -> io::Result<()>,
        impl FnOnce(&str, Option<serde_json::Value>),
    ),
    observe: impl FnMut(EngineText) -> F,
) -> io::Result<EngineEnd> {
    let expires = Instant::now() + limits.timeout;
    let mut stop = std::pin::pin!(stop);
    let guard = tokio::select! {
        biased;
        _ = &mut stop => return Ok(EngineEnd::Stopped(None)),
        _ = sleep_until(expires) => return Err(io::ErrorKind::TimedOut.into()),
        guard = lease.lock() => guard,
    };
    validate(&guard, PreparedTurnCheck::BeforeSpawn)?;
    let process = omb_backend::engine::probe_process::ProbeProcess::spawn(&mut launch.command()?)?;
    let (on_spawn, on_confirmed) = lifecycle;
    on_spawn(&guard, process.group())?;
    drop(guard);
    let invocation = &launch.invocation;
    let prepared = &launch;
    let startup = EngineInput {
        bytes: invocation.startup_bytes(),
        message_id: None,
        timeout: expires.saturating_duration_since(Instant::now()),
        output_max: limits.output_max,
        persist_session: |_: &str, model| async move {
            let guard = lease.lock().await;
            validate(&guard, PreparedTurnCheck::BeforeCursorWrite)?;
            let session = &prepared.invocation.expected_session_id;
            prepared.persist_confirmed_session(&guard, session)?;
            on_confirmed(session, model);
            Ok(())
        },
    };
    read_spawned_claude_reply(
        process,
        &invocation.expected_session_id,
        (startup, limits.watchdog),
        hooks,
        stop,
        observe,
    )
    .await
}

/// Appends at most `allowance` bytes, through the next newline, to `line`, and returns how many it read;
/// zero only at the end of output. The buffer grows by doubling but never past the allowance, so a frame
/// that fills its cap does not reallocate to twice the cap while the old buffer is still held.
/// Cancel safe: bytes are moved out of the reader only together with their append.
async fn read_line_capped(
    output: &mut (impl tokio::io::AsyncBufRead + Unpin),
    line: &mut Vec<u8>,
    allowance: usize,
) -> io::Result<usize> {
    let limit = line.len().saturating_add(allowance);
    let mut read = 0;
    while line.len() < limit {
        let available = output.fill_buf().await?;
        if available.is_empty() {
            break;
        }
        let room = &available[..available.len().min(limit - line.len())];
        let (chunk, ended) = match room.iter().position(|byte| *byte == b'\n') {
            Some(end) => (&room[..=end], true),
            None => (room, false),
        };
        let taken = chunk.len();
        if line.capacity() - line.len() < taken {
            let grown = line
                .capacity()
                .saturating_mul(2)
                .max(line.len() + taken)
                .min(limit);
            line.reserve_exact(grown - line.len());
        }
        line.extend_from_slice(chunk);
        output.consume(taken);
        read += taken;
        if ended {
            break;
        }
    }
    Ok(read)
}

#[cfg(any(test, feature = "contract-fixture"))]
pub(super) async fn read_claude_reply<F, P>(
    command: &mut Command,
    expected_session: &str,
    startup: EngineInput<impl FnOnce(&str, Option<serde_json::Value>) -> P>,
    hooks: TurnHooks<'_>,
    stop: impl Future<Output = ()>,
    observe: impl FnMut(EngineText) -> F,
) -> io::Result<EngineEnd>
where
    F: Future<Output = io::Result<()>>,
    P: Future<Output = io::Result<()>>,
{
    let process = omb_backend::engine::probe_process::ProbeProcess::spawn(command)?;
    read_spawned_claude_reply(
        process,
        expected_session,
        (startup, None),
        hooks,
        stop,
        observe,
    )
    .await
}

async fn read_spawned_claude_reply<F, P>(
    mut process: omb_backend::engine::probe_process::ProbeProcess,
    expected_session: &str,
    input: (
        EngineInput<impl FnOnce(&str, Option<serde_json::Value>) -> P>,
        Option<ClaudeWatchdog>,
    ),
    hooks: TurnHooks<'_>,
    stop: impl Future<Output = ()>,
    mut observe: impl FnMut(EngineText) -> F,
) -> io::Result<EngineEnd>
where
    F: Future<Output = io::Result<()>>,
    P: Future<Output = io::Result<()>>,
{
    let TurnHooks {
        #[cfg(feature = "contract-fixture")]
        mut steering,
        #[cfg(feature = "contract-fixture")]
        recorder,
        mut direct,
        asks,
    } = hooks;
    let (startup, watchdog) = input;
    let engine = process.id();
    let mut sweep = watchdog.as_ref().map(|watchdog| {
        let mut sweep = tokio::time::interval_at(Instant::now() + watchdog.check, watchdog.check);
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        sweep
    });
    let mut stop = std::pin::pin!(stop);
    let expires = Instant::now() + startup.timeout;
    let mut deadline = std::pin::pin!(tokio::time::sleep_until(expires));
    let mut stdin = None;
    let mut output = None;
    let mut line = Vec::new();
    let mut interruptible = false;
    let (replies, mut to_engine) = mpsc::channel(1);
    let replies = EngineReplies(replies);
    let (close_cards, _) = watch::channel(false);
    let card_shown = Notify::new();
    let mut cards = FuturesUnordered::new();
    let result = async {
            let input_pipe = stdin.insert(process.take_stdin().expect("engine input pipe"));
            let input = startup.bytes;
            let initial_id = startup.message_id;
            let mut persist_session = Some(startup.persist_session);
            let mut initial_replay = initial_id.map(|_| input.len() + REPLAY_ENVELOPE_ALLOWANCE);
            tokio::select! {
                biased;
                _ = &mut stop => return Ok(EngineEnd::Stopped(None)),
                _ = &mut deadline => return Err(io::ErrorKind::TimedOut.into()),
                result = input_pipe.write_all(&input) => result?,
            }
            interruptible = true;
            if let Some(asks) = asks {
                for frame in input.split(|byte| *byte == b'\n').filter(|line| !line.is_empty()) {
                    asks.native("out", frame);
                }
            }
            drop(input);
            let output = output.insert(BufReader::new(process.take_stdout().expect("engine output pipe")));
            let mut cleanup = std::pin::pin!(async { process.cleanup_on_exit().await.map_err(cleanup_failure) });
            let mut exit = None;
            let mut skipping = false;
            let mut skipped = SkippedFrame::default();
            let mut tail = Vec::<u8>::new();
            let mut at_eof;
            let mut consumed = 0;
            let mut saw_delta = false;
            let mut running_tools = RunningTools::new();
            let mut quiet_since = Instant::now();
            let mut command_cpu = CommandCpu::default();
            let mut cpu_read = None::<(SystemTime, Pin<Box<dyn Future<Output = Option<u64>> + Send>>)>;
            let mut reply_result = ReplyResult::Pending;
            let mut unacknowledged = HashMap::<Uuid, usize>::new();
            let mut saw_reply = false;
            let mut initialized = false;
            let mut model_active = false;
            let mut auth_refusal = false;
            let mut last_assistant_usage = None;
            let mut context_tokens = None;
            let mut opening = None;
            let mut asked = 0_usize;
            let mut withdrawals = HashMap::new();
            loop {
                let start_by = match &reply_result {
                    ReplyResult::Held { start_by, .. } => *start_by,
                    _ => None,
                };
                if line.is_empty() {
                    line.shrink_to(RETAINED_LINE);
                }
                let remaining = startup.output_max - consumed;
                let replay_cap = unacknowledged.values().copied().chain(initial_replay).max().unwrap_or(0);
                let line_cap = unacknowledged.values().copied().chain(initial_replay)
                    .fold(remaining.min(MAX_ENGINE_LINE), usize::max);
                let user_cap = line_cap.min(replay_cap.max(HELD_USER_FRAME));
                let cap_of = |line: &[u8]| if line.starts_with(USER_FRAME) { user_cap } else { line_cap };
                tokio::select! {
                    biased;
                    _ = &mut stop => return Ok(EngineEnd::Stopped(None)),
                    _ = async { sleep_until(start_by.expect("steer start deadline")).await }, if start_by.is_some() => {
                        if let ReplyResult::Held { result, .. } = reply_result
                            && saw_reply
                        {
                            return Ok(EngineEnd::Completed(result));
                        }
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    _ = &mut deadline, if cards.is_empty() || watchdog.is_none() => {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    reply = to_engine.recv(), if !cards.is_empty() => {
                        let EngineReply { frame, written } = reply.expect("the loop holds a sender");
                        let result = match stdin.as_mut() {
                            Some(input) => tokio::select! {
                                biased;
                                _ = &mut stop => return Ok(EngineEnd::Stopped(None)),
                                _ = &mut deadline, if watchdog.is_none() => return Err(io::ErrorKind::TimedOut.into()),
                                result = input.write_all(&frame) => result,
                            },
                            None => Err(io::ErrorKind::BrokenPipe.into()),
                        };
                        let _ = written.send(result);
                        continue;
                    }
                    _ = card_shown.notified(), if opening.is_some() => {
                        opening = None;
                        continue;
                    }
                    Some((card, request_id, asked)) = cards.next(), if !cards.is_empty() => {
                        let withdrawn = withdrawals.remove(&request_id).is_none();
                        if opening == Some(card) {
                            opening = None;
                        }
                        if !matches!(reply_result, ReplyResult::Finished(_)) {
                            if matches!(asked?, Asked::Stopped) && !withdrawn {
                                return Ok(EngineEnd::Stopped(None));
                            }
                            if let Some(watchdog) = &watchdog {
                                quiet_since = Instant::now();
                                deadline.as_mut().reset(quiet_since + watchdog.silence(&running_tools));
                            }
                        }
                        continue;
                    }
                    result = &mut cleanup, if exit.is_none() => {
                        exit = Some(result?);
                        continue;
                    }
                    _ = async { sweep.as_mut().expect("watchdog sweep").tick().await }, if sweep.is_some() => {
                        if cpu_read.is_none()
                            && !matches!(reply_result, ReplyResult::Finished(_))
                            && let (Some(watchdog), Some(engine)) = (&watchdog, engine)
                            && quiet_since.elapsed() >= watchdog.inactivity
                            && let Some(since) = oldest_command(&running_tools)
                        {
                            cpu_read = Some((since, (watchdog.command_cpu)(engine, since)));
                        }
                        continue;
                    }
                    read = async { cpu_read.as_mut().expect("command CPU read").1.as_mut().await }, if cpu_read.is_some() => {
                        let since = cpu_read.take().expect("command CPU read").0;
                        if command_cpu.gained(since, read)
                            && !matches!(reply_result, ReplyResult::Finished(_))
                            && let Some(watchdog) = &watchdog
                        {
                            quiet_since = Instant::now();
                            deadline.as_mut().reset(quiet_since + watchdog.silence(&running_tools));
                        }
                        continue;
                    }
                    result = async {
                        let allowance = if skipping {
                            RETAINED_LINE
                        } else if line.len() < USER_FRAME.len() && USER_FRAME.starts_with(&line) {
                            USER_FRAME.len() - line.len()
                        } else {
                            cap_of(&line).saturating_sub(line.len()) + 1
                        };
                        read_line_capped(&mut *output, &mut line, allowance).await
                    }, if opening.is_none() => { at_eof = result? == 0; },
                    request = async {
                        if let Some(direct) = direct.as_mut()
                            && !matches!(reply_result, ReplyResult::Finished(_))
                            && unacknowledged.len() < MAX_UNACKNOWLEDGED_STEERS
                        {
                            return direct.next().await;
                        }
                        std::future::pending().await
                    } => {
                        let outcome = match (request, direct.as_ref()) {
                            (Some(request), Some(direct)) => direct.apply(request, stdin.as_mut().expect("steering input"), deadline.deadline()).await,
                            _ => SteerWrite::CloseInput,
                        };
                        match outcome {
                            SteerWrite::Sent { id, bytes } => {
                                unacknowledged.insert(id, bytes + REPLAY_ENVELOPE_ALLOWANCE);
                                if let ReplyResult::Held { start_by: Some(start_by), .. } = &mut reply_result {
                                    *start_by = Instant::now() + STEER_START_GRACE;
                                }
                            }
                            SteerWrite::CloseInput => {
                                direct = None;
                                drop(stdin.take());
                            }
                            SteerWrite::NoFrame => {}
                        }
                        continue;
                    }
                    request = async {
                        #[cfg(feature = "contract-fixture")]
                        if let Some(steering) = steering.as_mut()
                            && !matches!(reply_result, ReplyResult::Finished(_))
                            && unacknowledged.len() < MAX_UNACKNOWLEDGED_STEERS
                        {
                            return steering.next().await;
                        }
                        std::future::pending().await
                    } => {
                        #[cfg(not(feature = "contract-fixture"))]
                        let () = request;
                        #[cfg(feature = "contract-fixture")]
                        {
                        let outcome = match request {
                            Some(request) => request.apply(stdin.as_mut().expect("steering input"), deadline.deadline()).await,
                            None => SteerWrite::CloseInput,
                        };
                        match outcome {
                            SteerWrite::Sent { id, bytes } => {
                                unacknowledged.insert(id, bytes + REPLAY_ENVELOPE_ALLOWANCE);
                                if let ReplyResult::Held { start_by: Some(start_by), .. } = &mut reply_result {
                                    *start_by = Instant::now() + STEER_START_GRACE;
                                }
                            }
                            SteerWrite::CloseInput => {
                                steering = None;
                                drop(stdin.take());
                            }
                            SteerWrite::NoFrame => {}
                        }
                        }
                        continue;
                    }
                };
                if line.is_empty() {
                    if initialized && let Some(watchdog) = &watchdog {
                        let exit = Instant::now() + watchdog.exit;
                        let deadline_at = deadline.deadline().min(exit);
                        deadline.as_mut().reset(deadline_at);
                    }
                    break;
                }
                let too_large = || io::Error::other("Claude engine output exceeded limit");
                let cap = cap_of(&line);
                if !skipping && !at_eof && line.last() != Some(&b'\n') && line.len() <= cap {
                    continue;
                }
                if skipping || line.len() > cap {
                    if line.len() > remaining {
                        return Err(too_large());
                    }
                    let finished = matches!(reply_result, ReplyResult::Finished(_));
                    if !skipping && !finished && !line.starts_with(USER_FRAME) {
                        return Err(io::Error::other(format!("Claude engine wrote a line over {cap} bytes")));
                    }
                    if !skipping {
                        skipped = SkippedFrame::default();
                        tail.clear();
                        skipped.scan(&line[..line.len().min(RETAINED_LINE)]);
                        if !finished && !skipped.replay {
                            end_echoed_tools(&line, &mut running_tools);
                            model_active = true;
                            auth_refusal = false;
                            if let Some(watchdog) = &watchdog {
                                deadline.as_mut().reset(Instant::now() + watchdog.silence(&running_tools));
                            }
                        }
                    }
                    tail.extend_from_slice(&line[line.len().saturating_sub(FRAME_TAIL)..]);
                    tail.drain(..tail.len().saturating_sub(FRAME_TAIL));
                    consumed += line.len();
                    skipping = line.last() != Some(&b'\n');
                    if !skipping {
                        skipped.scan(&tail);
                        acknowledge_skipped_replay(&skipped, initial_id, &mut initial_replay, &mut unacknowledged);
                    }
                    line.clear();
                    continue;
                }
                if let Some(asks) = asks { asks.native("in", &line); }
                let frame = if matches!(reply_result, ReplyResult::Finished(_)) || line.iter().all(u8::is_ascii_whitespace) {
                    EngineFrame::Other
                } else {
                    serde_json::from_slice::<EngineFrame>(&line)?
                };
                let replay_allowance = match &frame {
                    EngineFrame::User { uuid: Some(id), is_replay: true, .. } => {
                        Uuid::parse_str(id).ok().and_then(|id| {
                            if Some(id) == initial_id {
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
                if let EngineFrame::Assistant {
                    message,
                    parent_tool_use_id: None,
                    is_api_error_message: Some(marker),
                    error: Some(error),
                } = &frame
                    && marker.as_bool() == Some(true)
                    && error.as_str() == Some("authentication_failed")
                    && message.model.as_ref().and_then(serde_json::Value::as_str) == Some("<synthetic>")
                    && !message.content.is_empty()
                    && message.content.iter().all(|block| matches!(block, Content::Text { .. }))
                {
                    auth_refusal = !model_active;
                    line.clear();
                    continue;
                }
                if let Some(watchdog) = &watchdog
                    && !matches!(
                        frame,
                        EngineFrame::Other
                            | EngineFrame::RateLimitEvent
                            | EngineFrame::User { is_replay: true, .. }
                    )
                {
                    track_tools(&frame, &line, &mut running_tools);
                    quiet_since = Instant::now();
                    deadline.as_mut().reset(quiet_since + watchdog.silence(&running_tools));
                }
                match &frame {
                    EngineFrame::System { subtype, .. } if subtype == "init" || subtype == "status" => {}
                    EngineFrame::User { is_replay: true, .. } | EngineFrame::RateLimitEvent => {}
                    EngineFrame::Result { is_error: true, total_cost_usd, .. }
                        if auth_refusal && total_cost_usd.is_none_or(|cost| cost == 0.0) =>
                    {
                        return Err(io::Error::new(io::ErrorKind::PermissionDenied, ClaudeSignedOut));
                    }
                    _ => {
                        model_active = true;
                        auth_refusal = false;
                    }
                }
                if !initialized && matches!(frame,
                    EngineFrame::Assistant { .. } | EngineFrame::StreamEvent { .. }
                    | EngineFrame::Result { is_error: false, .. }
                ) {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "Claude replied before confirming the launch session"));
                }
                match frame {
                    EngineFrame::ControlRequest { request_id, request } => {
                        if let Some(asks) = asks
                            && matches!(request, EngineControl::CanUseTool { .. } | EngineControl::McpMessage { .. })
                        {
                            asked += 1;
                            opening = Some(asked);
                            let card = asked;
                            let line = std::mem::take(&mut line);
                            let mut closing = close_cards.subscribe();
                            let (withdraw, withdrawn) = oneshot::channel::<()>();
                            withdrawals.insert(request_id.clone(), withdraw);
                            let (replies, card_shown) = (&replies, &card_shown);
                            cards.push(async move {
                                let engine_withdrew = AtomicBool::new(false);
                                let ended = std::pin::pin!(async {
                                    tokio::select! {
                                        biased;
                                        _ = closing.wait_for(|closed| *closed) => {}
                                        Ok(()) = withdrawn => engine_withdrew.store(true, Ordering::Relaxed),
                                    }
                                });
                                let mut asked = asks.permission(&request_id, request, &line, replies, ended, card_shown).await;
                                if engine_withdrew.load(Ordering::Relaxed) && matches!(asked, Ok(Asked::Stopped)) {
                                    asked = asks.withdrawn().await.map(|()| Asked::Stopped);
                                }
                                (card, request_id, asked)
                            });
                            continue;
                        }
                        let input = stdin.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
                        #[cfg(feature = "contract-fixture")]
                        if let Some(recorder) = recorder
                            && fixture_approval(&request)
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
                                return Ok(EngineEnd::Stopped(None));
                            };
                            let written = async {
                                let response = response_frame(request, &request_id, Some(fixture_reply(vote.decision)))?;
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
                                return Ok(EngineEnd::Stopped(None));
                            }
                            line.clear();
                            continue;
                        }
                        let response = response_frame(request, &request_id, None)?;
                        tokio::select! {
                            biased;
                            _ = &mut stop => return Ok(EngineEnd::Stopped(None)),
                            _ = &mut deadline => return Err(io::ErrorKind::TimedOut.into()),
                            result = input.write_all(&response) => result?,
                        }
                    }
                    EngineFrame::ControlCancelRequest { request_id } => {
                        if let Some(withdraw) = withdrawals.remove(&request_id) {
                            let _ = withdraw.send(());
                        }
                    }
                    EngineFrame::User { is_replay: false, message: Some(message), .. } => {
                        if let Some(asks) = asks {
                            asks.tool_failed(&message).await?;
                        }
                    }
                    EngineFrame::Assistant {
                        message,
                        parent_tool_use_id: None,
                        ..
                    } => {
                        if let Some(usage) = message.usage {
                            context_tokens = Some(usage.input_tokens.unwrap_or(0)
                                .saturating_add(usage.cache_read_input_tokens.unwrap_or(0))
                                .saturating_add(usage.cache_creation_input_tokens.unwrap_or(0)));
                            last_assistant_usage = Some(TurnUsage {
                                input: usage.input_tokens.unwrap_or(0)
                                    .saturating_add(usage.cache_read_input_tokens.unwrap_or(0)),
                                output: usage.output_tokens.unwrap_or(0),
                                cached_input: usage.cache_read_input_tokens,
                            });
                        }
                        for block in message.content {
                            let Content::Text { text } = block else {
                                continue;
                            };
                            if text.trim().is_empty() {
                                continue;
                            }
                            if !saw_delta {
                                tokio::select! {
                                    biased;
                                    _ = &mut stop => return Ok(EngineEnd::Stopped(None)),
                                    _ = &mut deadline => return Err(io::ErrorKind::TimedOut.into()),
                                    result = observe(EngineText::Delta(text.clone())) => result?,
                                }
                            }
                            saw_delta = false;
                            // A committed SQLite write must publish before cancellation can settle the turn.
                            observe(EngineText::Committed(text)).await?;
                            saw_reply = true;
                        }
                        if let Some(asks) = asks {
                            asks.tool_started(&line).await?;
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
                        tokio::select! {
                            biased;
                            _ = &mut stop => return Ok(EngineEnd::Stopped(None)),
                            _ = &mut deadline => return Err(io::ErrorKind::TimedOut.into()),
                            result = observe(EngineText::Delta(text)) => result?,
                        }
                    }
                    EngineFrame::Result {
                        is_error: false,
                        usage,
                        total_cost_usd,
                        queued_turn_count,
                        ..
                    } => {
                        interruptible = false;
                        let result = merge_native_result(reply_result, Completion {
                            context_tokens,
                            usage: usage.map(TurnUsage::from),
                            cost: total_cost_usd,
                            context_window: None,
                            previewed: false,
                        });
                        reply_result = if !unacknowledged.is_empty() || queued_turn_count.unwrap_or(0) > 0 {
                            ReplyResult::Held { result, start_by: Some(Instant::now() + STEER_START_GRACE) }
                        } else {
                            if let Some(watchdog) = &watchdog {
                                deadline.as_mut().reset(Instant::now() + watchdog.exit);
                            }
                            drop(stdin.take());
                            close_cards.send_replace(true);
                            ReplyResult::Finished(result)
                        };
                    }
                    EngineFrame::System { subtype, session_id, model } if subtype == "init" => {
                        if session_id.as_deref() != Some(expected_session) {
                            return Err(io::Error::new(io::ErrorKind::InvalidData, "Claude init session does not match the launch"));
                        }
                        if let Some(persist_session) = persist_session.take() {
                            let model = model.filter(|value| value.is_string());
                            tokio::select! {
                                biased;
                                _ = &mut stop => return Ok(EngineEnd::Stopped(None)),
                                _ = &mut deadline => return Err(io::ErrorKind::TimedOut.into()),
                                result = persist_session(expected_session, model) => result?,
                            }
                            initialized = true;
                        }
                        if let ReplyResult::Held { start_by, .. } = &mut reply_result {
                            *start_by = None;
                        }
                    }
                    EngineFrame::Result {
                        is_error: true, usage, total_cost_usd, terminal_reason, subtype, stop_reason, ..
                    } => {
                        return Err(io::Error::other(ClaudeResultFailure {
                            completion: Completion {
                                context_tokens,
                                usage: usage.map(TurnUsage::from).or(last_assistant_usage),
                                cost: total_cost_usd,
                                context_window: None,
                                previewed: false,
                            },
                            stop_reason: terminal_reason
                                .or_else(|| subtype.filter(|subtype| subtype != "success"))
                                .or(stop_reason),
                        }));
                    }
                    _ => {}
                }
                line.clear();
            }
            let status = match exit {
                Some(status) => status,
                None => tokio::select! {
                    biased;
                    _ = &mut stop => return Ok(EngineEnd::Stopped(None)),
                    _ = &mut deadline => return Err(io::ErrorKind::TimedOut.into()),
                    status = &mut cleanup => status?,
                },
            };
            if status.code == Some(0)
                && saw_reply
                && let ReplyResult::Finished(completion) | ReplyResult::Held { result: completion, .. } = reply_result
            {
                Ok(EngineEnd::Completed(completion))
            } else {
                Err(io::Error::other(
                    "Claude engine did not complete a text reply",
                ))
            }
        }
        .await;
    close_cards.send_replace(true);
    drop(to_engine);
    let mut closed = Ok(());
    while let Some((.., asked)) = cards.next().await {
        if let Err(cause) = asked
            && cause.kind() != io::ErrorKind::BrokenPipe
        {
            closed = Err(cause);
        }
    }
    let result = result.and_then(|end| closed.map(|()| end));
    let result = match (result, stdin.as_mut(), output.as_mut()) {
        (Ok(EngineEnd::Stopped(None)), Some(input), Some(output)) if interruptible => {
            Ok(EngineEnd::Stopped(
                interrupted_cost(
                    input,
                    output,
                    &mut line,
                    watchdog
                        .as_ref()
                        .map(|watchdog| watchdog.exit)
                        .unwrap_or(Duration::MAX),
                    asks,
                )
                .await,
            ))
        }
        (result, ..) => result,
    };
    process.finish().await.map_err(cleanup_failure)?;
    result
}

/// Claude Code 2.1 answers an `interrupt` control request with the turn's `result`, whose `total_cost_usd` pinned Node
/// reports as the stopped turn's cost. Pinned Node ends a CLI that has not answered within 10 s.
async fn interrupted_cost(
    input: &mut (impl tokio::io::AsyncWrite + Unpin),
    output: &mut (impl tokio::io::AsyncBufRead + Unpin),
    line: &mut Vec<u8>,
    exit_grace: Duration,
    asks: Option<&super::claude_dispatch::asks::Asks>,
) -> Option<f64> {
    const INTERRUPT_SETTLE: Duration = Duration::from_secs(10);
    let request = json!({
        "type": "control_request", "request_id": Uuid::new_v4().to_string(), "request": { "subtype": "interrupt" },
    });
    let mut frame = serde_json::to_vec(&request).ok()?;
    frame.push(b'\n');
    tokio::time::timeout(INTERRUPT_SETTLE.min(exit_grace), async {
        input.write_all(&frame).await.ok()?;
        loop {
            if !line.ends_with(b"\n") {
                let allowance = MAX_ENGINE_LINE.checked_sub(line.len())? as u64;
                if (&mut *output)
                    .take(allowance)
                    .read_until(b'\n', line)
                    .await
                    .ok()?
                    == 0
                {
                    return None;
                }
            }
            if let Some(asks) = asks {
                asks.native("in", line);
            }
            if let Ok(EngineFrame::Result { total_cost_usd, .. }) = serde_json::from_slice(line) {
                return Some(total_cost_usd);
            }
            line.clear();
        }
    })
    .await
    .ok()
    .flatten()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn interrupt_preserves_the_cli_zero_cost_result() {
        let mut input = tokio::io::sink();
        let bytes = b"{\"type\":\"result\",\"is_error\":false,\"total_cost_usd\":0}\n";
        let mut output = BufReader::new(&bytes[..]);
        let cost = interrupted_cost(
            &mut input,
            &mut output,
            &mut Vec::new(),
            Duration::from_secs(10),
            None,
        )
        .await;
        assert_eq!(cost, Some(0.0));
    }

    #[tokio::test]
    async fn claude_runner_classifies_signed_out_only_before_model_activity() {
        let init = r#"{"type":"system","subtype":"init","session_id":"expected"}"#;
        let status = r#"{"type":"system","subtype":"status","status":"requesting"}"#;
        let refusal = r#"{"type":"assistant","is_api_error_message":true,"error":"authentication_failed","message":{"model":"<synthetic>","content":[{"type":"text","text":"private provider detail"}]}}"#;
        let error = r#"{"type":"result","is_error":true,"total_cost_usd":0}"#;
        let prose = r#"{"type":"assistant","message":{"model":"claude","content":[{"type":"text","text":"Please sign in"}]}}"#;
        for (frames, signed_out, expected_text, stop_reason) in [
            (vec![init, status, refusal, error], true, None, None),
            (
                vec![init, prose, refusal, error],
                false,
                Some("Please sign in"),
                None,
            ),
            (
                vec![init, prose, error],
                false,
                Some("Please sign in"),
                None,
            ),
            (
                vec![
                    init,
                    r#"{"type":"result","is_error":true,"terminal_reason":"api_error","subtype":"error_during_execution","stop_reason":"stop_sequence"}"#,
                ],
                false,
                None,
                Some("api_error"),
            ),
            (
                vec![
                    init,
                    r#"{"type":"result","is_error":true,"subtype":"success","stop_reason":"stop_sequence"}"#,
                ],
                false,
                None,
                Some("stop_sequence"),
            ),
            (
                vec![
                    init,
                    refusal,
                    r#"{"type":"result","is_error":true,"total_cost_usd":0.25}"#,
                ],
                false,
                None,
                None,
            ),
        ] {
            let mut command = Command::new("/bin/sh");
            command
                .args([
                    "-c",
                    "IFS= read -r input; printf '%s\n' \"$@\"",
                    "claude-test",
                ])
                .args(frames)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped());
            let mut committed = Vec::new();
            let result = read_claude_reply(
                &mut command,
                "expected",
                EngineInput {
                    bytes: b"start\n".to_vec(),
                    message_id: None,
                    timeout: Duration::from_secs(5),
                    output_max: 64 * 1024,
                    persist_session: |_: &str, _| std::future::ready(Ok(())),
                },
                TurnHooks::default(),
                std::future::pending(),
                |event| {
                    if let EngineText::Committed(text) = event {
                        committed.push(text);
                    }
                    std::future::ready(Ok(()))
                },
            )
            .await;
            let Err(error) = result else {
                panic!("expected engine failure")
            };
            assert_eq!(
                error
                    .get_ref()
                    .is_some_and(|error| error.is::<ClaudeSignedOut>()),
                signed_out,
                "{error:?}"
            );
            if !signed_out {
                let failure = error
                    .get_ref()
                    .and_then(|error| error.downcast_ref::<ClaudeResultFailure>())
                    .unwrap();
                assert!(failure.completion.usage.is_none());
                assert_eq!(failure.stop_reason.as_deref(), stop_reason);
            }
            assert_eq!(committed, expected_text.into_iter().collect::<Vec<_>>());
            assert!(!error.to_string().contains("private provider detail"));
        }
    }

    #[tokio::test]
    async fn claude_runner_renews_on_every_engine_event_and_waits_longer_for_a_running_tool() {
        let frames = [
            r#"{"type":"system","subtype":"init","session_id":"expected"}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"reply"}}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"reply"}]}}"#,
            r#"{"type":"result","is_error":false}"#,
            r#"{"type":"user","isReplay":true}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"tool-1","name":"Bash","input":{}}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tool-1","content":"ok"}]}}"#,
            r#"{"type":"tool_progress","tool_use_id":"tool-1"}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"hmm"}}}"#,
        ];
        let mut wrong = Vec::new();
        for (name, script, completes) in [
            (
                "reply activity",
                r#"sleep 1; printf '%s\n' "$2"; sleep 1; printf '%s\n' "$3" "$4"; sleep 1.5"#,
                true,
            ),
            (
                "blank, unknown and replayed lines",
                r#"for n in 1 2 3 4 5 6 7 8 9 10; do sleep .3; printf '%s\n\n' "$5" '{"type":"ignored"}'; done; printf '%s\n' "$3" "$4""#,
                false,
            ),
            (
                "exit after the result",
                r#"printf '%s\n' "$3" "$4"; sleep 6"#,
                false,
            ),
            (
                "events without reply text",
                r#"for f in "$9" "$6" "$8" "$7"; do sleep .8; printf '%s\n' "$f"; done; printf '%s\n' "$3" "$4""#,
                true,
            ),
            (
                "silent running tool",
                r#"printf '%s\n' "$6"; sleep 3.5; printf '%s\n' "$7" "$3" "$4""#,
                true,
            ),
            (
                "tool silent past its limit",
                r#"printf '%s\n' "$6"; sleep 8; printf '%s\n' "$7" "$3" "$4""#,
                false,
            ),
            (
                "silence after the tool ended",
                r#"printf '%s\n' "$6" "$7"; sleep 3.5; printf '%s\n' "$3" "$4""#,
                false,
            ),
        ] {
            let mut command = Command::new("/bin/sh");
            command
                .arg("-c")
                .arg(format!(
                    r#"IFS= read -r input; printf '%s\n' "$1"; {script}"#
                ))
                .arg("claude-test")
                .args(frames)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped());
            let process =
                omb_backend::engine::probe_process::ProbeProcess::spawn(&mut command).unwrap();
            let startup = EngineInput {
                bytes: b"start\n".to_vec(),
                message_id: None,
                timeout: Duration::from_secs(10),
                output_max: 64 * 1024,
                persist_session: |_: &str, _| std::future::ready(Ok(())),
            };
            let watchdog = ClaudeWatchdog {
                inactivity: Duration::from_secs(2),
                tool: Duration::from_secs(6),
                exit: Duration::from_secs(3),
                check: Duration::from_secs(60),
                command_cpu: read_command_cpu,
            };
            let end = read_spawned_claude_reply(
                process,
                "expected",
                (startup, Some(watchdog)),
                TurnHooks::default(),
                std::future::pending(),
                |_| std::future::ready(Ok(())),
            )
            .await;
            let completed = match end {
                Ok(EngineEnd::Completed(_)) => true,
                Err(error) if error.kind() == io::ErrorKind::TimedOut => false,
                other => panic!("{name}: {:?}", other.err()),
            };
            if completed != completes {
                wrong.push(name);
            }
        }
        assert_eq!(wrong, Vec::<&str>::new());
    }

    #[global_allocator]
    static HEAP: TrackedHeap = TrackedHeap;

    struct TrackedHeap;

    thread_local! {
        static TRACKED: std::cell::Cell<Option<(isize, isize)>> = const { std::cell::Cell::new(None) };
    }

    fn track(change: isize) {
        let _ = TRACKED.try_with(|tracked| {
            if let Some((live, peak)) = tracked.get() {
                let live = live + change;
                tracked.set(Some((live, peak.max(live))));
            }
        });
    }

    // SAFETY: every method forwards the caller's pointer and layout to `System` unchanged.
    unsafe impl std::alloc::GlobalAlloc for TrackedHeap {
        unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
            // SAFETY: the caller upholds `GlobalAlloc::alloc` for `layout`.
            let pointer = unsafe { std::alloc::System.alloc(layout) };
            if !pointer.is_null() {
                track(layout.size() as isize);
            }
            pointer
        }

        unsafe fn dealloc(&self, pointer: *mut u8, layout: std::alloc::Layout) {
            // SAFETY: `pointer` was allocated by `System` with `layout`.
            unsafe { std::alloc::System.dealloc(pointer, layout) };
            track(-(layout.size() as isize));
        }
    }

    async fn with_peak_heap<T>(run: impl Future<Output = T>) -> (T, usize) {
        TRACKED.with(|tracked| tracked.set(Some((0, 0))));
        let value = run.await;
        let (_, peak) = TRACKED.with(|tracked| tracked.replace(None)).unwrap();
        (value, peak.max(0) as usize)
    }

    async fn run_oversized(
        script: &str,
        frames: &[&str],
    ) -> (io::Result<EngineEnd>, Vec<String>, usize) {
        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg(format!("IFS= read -r input; {script}"))
            .arg("claude-test")
            .args(frames)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        let mut committed = Vec::new();
        let (end, peak) = with_peak_heap(read_claude_reply(
            &mut command,
            "expected",
            EngineInput {
                bytes: b"start\n".to_vec(),
                message_id: None,
                timeout: Duration::from_secs(30),
                output_max: PreparedTurnLimits::PRODUCTION.output_max,
                persist_session: |_: &str, _| std::future::ready(Ok(())),
            },
            TurnHooks::default(),
            std::future::pending(),
            |event| {
                if let EngineText::Committed(text) = event {
                    committed.push(text);
                }
                std::future::ready(Ok(()))
            },
        ))
        .await;
        (end, committed, peak)
    }

    const OVERSIZED_FRAMES: [&str; 7] = [
        r#"{"type":"system","subtype":"init","session_id":"expected"}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"tool-1","name":"Read","input":{}}]}}"#,
        r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tool-1","content":""#,
        r#""}]},"tool_use_result":{}}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"reply"}]}}"#,
        r#"{"type":"result","is_error":false}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":""#,
    ];

    fn oversized_body(bytes: usize) -> String {
        format!("head -c {bytes} /dev/zero | tr '\\0' x")
    }

    #[tokio::test]
    async fn a_tool_result_echo_over_the_line_limit_is_skipped_without_being_held() {
        let body = 3 * HELD_USER_FRAME;
        let script = format!(
            r#"printf '%s\n' "$1" "$2"; printf '%s' "$3"; {}; printf '%s\n' "$4" "$5" "$6""#,
            oversized_body(body)
        );
        let (end, committed, peak) = run_oversized(&script, &OVERSIZED_FRAMES).await;
        assert!(
            matches!(end, Ok(EngineEnd::Completed(_))),
            "{:?}",
            end.err()
        );
        assert_eq!(committed, ["reply"]);
        assert!(
            peak <= 2 * HELD_USER_FRAME + 1024 * 1024,
            "peak heap {peak} for a {body}-byte line"
        );
    }

    #[tokio::test]
    async fn a_capped_line_never_grows_past_its_allowance() {
        // Whole pipe-sized chunks double the buffer from 64 KiB to exactly 4 MiB, so one byte more
        // would reallocate to 8 MiB while the old 4 MiB is still held.
        let allowance = HELD_USER_FRAME + 1;
        let body = vec![b'x'; 2 * HELD_USER_FRAME];
        let mut output = BufReader::with_capacity(64 * 1024, &body[..]);
        let mut line = Vec::with_capacity(64 * 1024);
        let (read, peak) =
            with_peak_heap(read_line_capped(&mut output, &mut line, allowance)).await;
        assert_eq!(read.unwrap(), allowance);
        assert_eq!(line.len(), allowance);
        assert!(line.capacity() <= allowance, "capacity {}", line.capacity());
        assert!(peak <= 2 * allowance, "peak heap {peak}");

        // A buffer whose doubling would pass the allowance grows only to the allowance.
        for start in [1_000, 3 * 1024 * 1024] {
            let mut output = BufReader::with_capacity(40_000, &body[..]);
            let mut line = Vec::with_capacity(start);
            read_line_capped(&mut output, &mut line, allowance)
                .await
                .unwrap();
            assert_eq!(line.len(), allowance);
            assert!(
                line.capacity() <= allowance,
                "capacity {} from {start}",
                line.capacity()
            );
        }

        // A short frame grows the buffer by doubling, not toward its large allowance.
        let mut output = BufReader::with_capacity(64 * 1024, &body[..2048]);
        let mut line = Vec::with_capacity(1024);
        line.extend_from_slice(&[b'x'; 1024]);
        read_line_capped(&mut output, &mut line, allowance)
            .await
            .unwrap();
        assert_eq!(line.len(), 3072);
        assert!(line.capacity() < 64 * 1024, "capacity {}", line.capacity());

        // A frame that fits the spare room, exactly or with room left, does not grow the buffer.
        for spare in [6, 64 * 1024] {
            let mut output = BufReader::with_capacity(64 * 1024, &b"short\nnext"[..]);
            let mut line = Vec::with_capacity(spare);
            read_line_capped(&mut output, &mut line, allowance)
                .await
                .unwrap();
            assert_eq!(line.capacity(), spare);
        }

        let mut output = BufReader::with_capacity(64 * 1024, &b"short\nnext"[..]);
        let mut line = Vec::new();
        assert_eq!(
            read_line_capped(&mut output, &mut line, allowance)
                .await
                .unwrap(),
            6
        );
        assert_eq!(line, b"short\n");
        line.clear();
        assert_eq!(
            read_line_capped(&mut output, &mut line, 2).await.unwrap(),
            2
        );
        assert_eq!(line, b"ne");
        assert_eq!(
            read_line_capped(&mut output, &mut line, 9).await.unwrap(),
            2
        );
        assert_eq!(line, b"next");
        assert_eq!(
            read_line_capped(&mut output, &mut line, 9).await.unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn a_12_mib_tool_result_echo_is_streamed_past_under_a_fixed_heap_bound() {
        // Fixed sizes on purpose: the test above scales with HELD_USER_FRAME, so raising
        // that constant would hold a 12 MiB tool result whole and still pass there.
        let body = 12 * 1024 * 1024;
        let script = format!(
            r#"printf '%s\n' "$1" "$2"; printf '%s' "$3"; {}; printf '%s\n' "$4" "$5" "$6""#,
            oversized_body(body)
        );
        let (end, committed, peak) = run_oversized(&script, &OVERSIZED_FRAMES).await;
        assert!(
            matches!(end, Ok(EngineEnd::Completed(_))),
            "{:?}",
            end.err()
        );
        assert_eq!(committed, ["reply"]);
        assert!(
            peak <= 9 * 1024 * 1024,
            "peak heap {peak} for a {body}-byte tool result echo"
        );
    }

    #[tokio::test]
    async fn a_tool_result_echo_over_the_line_limit_still_ends_its_tool() {
        let script = format!(
            r#"printf '%s\n' "$1" "$2"; printf '%s' "$3"; {}; printf '%s\n' "$4"; sleep 3.5; printf '%s\n' "$5" "$6""#,
            oversized_body(2 * HELD_USER_FRAME)
        );
        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg(format!("IFS= read -r input; {script}"))
            .arg("claude-test")
            .args(OVERSIZED_FRAMES)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        let process =
            omb_backend::engine::probe_process::ProbeProcess::spawn(&mut command).unwrap();
        let end = read_spawned_claude_reply(
            process,
            "expected",
            (
                EngineInput {
                    bytes: b"start\n".to_vec(),
                    message_id: None,
                    timeout: Duration::from_secs(30),
                    output_max: PreparedTurnLimits::PRODUCTION.output_max,
                    persist_session: |_: &str, _| std::future::ready(Ok(())),
                },
                Some(ClaudeWatchdog {
                    inactivity: Duration::from_secs(2),
                    tool: Duration::from_secs(60),
                    exit: Duration::from_secs(3),
                    check: Duration::from_secs(60),
                    command_cpu: read_command_cpu,
                }),
            ),
            TurnHooks::default(),
            std::future::pending(),
            |_| std::future::ready(Ok(())),
        )
        .await;
        assert_eq!(
            end.err().map(|error| error.kind()),
            Some(io::ErrorKind::TimedOut),
            "the tool the echo answered still counts as running"
        );
    }

    #[tokio::test]
    async fn stop_interrupts_a_line_that_is_still_being_skipped() {
        let script = format!(
            r#"printf '%s\n' "$1" "$2"; printf '%s' "$3"; {}; sleep 30"#,
            oversized_body(2 * HELD_USER_FRAME)
        );
        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg(format!("IFS= read -r input; {script}"))
            .arg("claude-test")
            .args(OVERSIZED_FRAMES)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        let started = Instant::now();
        let end = read_claude_reply(
            &mut command,
            "expected",
            EngineInput {
                bytes: b"start\n".to_vec(),
                message_id: None,
                timeout: Duration::from_secs(60),
                output_max: PreparedTurnLimits::PRODUCTION.output_max,
                persist_session: |_: &str, _| std::future::ready(Ok(())),
            },
            TurnHooks::default(),
            tokio::time::sleep(Duration::from_secs(2)),
            |_| std::future::ready(Ok(())),
        )
        .await;
        assert!(
            matches!(end, Ok(EngineEnd::Stopped(None))),
            "{:?}",
            end.err()
        );
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    #[tokio::test]
    async fn a_large_final_message_completes_the_turn_like_pinned_node() {
        let size = 6 * 1024 * 1024;
        let script = format!(
            r#"printf '%s\n' "$1"; printf '%s' '{{"type":"assistant","message":{{"content":[{{"type":"text","text":"'; {}; printf '%s\n' '"}}]}}}}' "$6""#,
            oversized_body(size)
        );
        let (end, committed, _) = run_oversized(&script, &OVERSIZED_FRAMES).await;
        assert!(
            matches!(end, Ok(EngineEnd::Completed(_))),
            "{:?}",
            end.err()
        );
        assert_eq!(committed.len(), 1);
        assert_eq!(committed[0].len(), size);
    }

    #[test]
    fn a_skipped_replay_over_its_allowance_acknowledges_its_steer() {
        let (steer, other, initial) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let echo = |id: Uuid, replay: bool| {
            let mut bytes = br#"{"type":"user","message":{"content":""#.to_vec();
            bytes.resize(bytes.len() + 6 * 1024 * 1024, b'x');
            bytes.extend_from_slice(
                format!(r#""}},"session_id":"s","uuid":"{id}","isReplay":{replay}}}"#).as_bytes(),
            );
            let mut frame = SkippedFrame::default();
            frame.scan(&bytes[..bytes.len().min(RETAINED_LINE)]);
            frame.scan(&bytes[bytes.len() - FRAME_TAIL..]);
            frame
        };
        let mut unacknowledged = HashMap::from([(steer, 300), (other, 300)]);
        let mut initial_replay = Some(300);
        acknowledge_skipped_replay(
            &echo(steer, true),
            Some(initial),
            &mut initial_replay,
            &mut unacknowledged,
        );
        assert_eq!(unacknowledged.keys().copied().collect::<Vec<_>>(), [other]);
        assert_eq!(initial_replay, Some(300));
        acknowledge_skipped_replay(
            &echo(other, false),
            Some(initial),
            &mut initial_replay,
            &mut unacknowledged,
        );
        assert_eq!(
            unacknowledged.len(),
            1,
            "a frame that is not a replay acknowledges nothing"
        );
        acknowledge_skipped_replay(
            &echo(initial, true),
            Some(initial),
            &mut initial_replay,
            &mut unacknowledged,
        );
        assert_eq!(initial_replay, None);
        assert_eq!(unacknowledged.len(), 1);
    }

    #[test]
    fn a_skipped_frame_is_a_replay_only_by_its_own_marks() {
        let id = "6f1c2d3e-4a5b-4c6d-8e7f-90a1b2c3d4e5";
        let mut frame = SkippedFrame::default();
        frame.scan(br#"{"type":"user","message":{"content":"x"#);
        assert!(!frame.replay && frame.uuid.is_none());
        frame.scan(format!(r#"y"}},"uuid":"{id}","isReplay":true}}"#).as_bytes());
        assert!(frame.replay);
        assert_eq!(frame.uuid, Uuid::parse_str(id).ok());
        let mut result = SkippedFrame::default();
        result.scan(format!(r#"{{"type":"user","uuid":"{id}","isReplay":false}}"#).as_bytes());
        assert!(!result.replay);
    }

    #[tokio::test]
    async fn a_frame_the_runner_must_read_fails_the_turn_past_the_line_limit() {
        let reply = format!(
            r#"printf '%s\n' "$1"; printf '%s' "$7"; {}; printf '%s\n' '"}}]}}}}' "$6""#,
            oversized_body(MAX_ENGINE_LINE + 1)
        );
        let (end, committed, peak) = run_oversized(&reply, &OVERSIZED_FRAMES).await;
        let Err(error) = end else {
            panic!("an oversized reply frame completed the turn")
        };
        assert_eq!(
            error.to_string(),
            format!("Claude engine wrote a line over {MAX_ENGINE_LINE} bytes")
        );
        assert!(committed.is_empty());
        assert!(
            peak <= 2 * MAX_ENGINE_LINE + 1024 * 1024,
            "peak heap {peak}"
        );

        let trailing = format!(
            r#"printf '%s\n' "$1" "$5" "$6"; printf '%s' "$7"; {}; printf '%s\n' '"}}]}}}}'"#,
            oversized_body(3 * MAX_ENGINE_LINE)
        );
        let (end, committed, peak) = run_oversized(&trailing, &OVERSIZED_FRAMES).await;
        assert!(
            matches!(end, Ok(EngineEnd::Completed(_))),
            "{:?}",
            end.err()
        );
        assert_eq!(committed, ["reply"]);
        assert!(
            peak <= 2 * MAX_ENGINE_LINE + 1024 * 1024,
            "peak heap {peak}"
        );
    }

    #[test]
    fn claude_production_limits_match_the_pinned_node_watchdog() {
        let watchdog = PreparedTurnLimits::PRODUCTION.watchdog.unwrap();
        assert_eq!(watchdog.inactivity, Duration::from_secs(20 * 60));
        assert_eq!(watchdog.tool, Duration::from_secs(2 * 60 * 60));
        assert_eq!(watchdog.check, Duration::from_secs(60));
    }

    #[test]
    fn a_command_cpu_read_renews_only_when_it_changed_since_the_last_read_of_that_command() {
        let first = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
        let second = SystemTime::UNIX_EPOCH + Duration::from_secs(2);
        let mut cpu = CommandCpu::default();
        let renewed: Vec<_> = [
            (first, None),
            (first, Some(10)),
            (first, Some(10)),
            (first, Some(15)),
            (first, None),
            (first, Some(15)),
            (first, Some(12)),
            (second, Some(40)),
            (first, Some(12)),
            (first, Some(13)),
        ]
        .into_iter()
        .map(|(since, read)| cpu.gained(since, read))
        .collect();
        assert_eq!(
            renewed,
            [
                false, false, false, true, false, false, true, false, false, true
            ]
        );
    }

    #[test]
    fn only_a_tool_with_a_command_is_a_running_command() {
        let line = br#"{"type":"assistant","message":{"content":[
            {"type":"tool_use","id":"bash","name":"Bash","input":{"command":"make"}},
            {"type":"tool_use","id":"blank","name":"Bash","input":{"command":" \n "}},
            {"type":"tool_use","id":"read","name":"Read","input":{"file_path":"x"}}]}}"#;
        let frame = serde_json::from_slice::<EngineFrame>(line).unwrap();
        let mut running = RunningTools::new();
        track_tools(&frame, line, &mut running);
        assert_eq!(running.len(), 3);
        assert!(running["bash"].is_some());
        assert_eq!((running["blank"], running["read"]), (None, None));
        assert_eq!(oldest_command(&running), running["bash"]);
    }

    fn gaining(_: u32, _: SystemTime) -> Pin<Box<dyn Future<Output = Option<u64>> + Send>> {
        static READS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Box::pin(std::future::ready(Some(
            READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        )))
    }

    fn constant(_: u32, _: SystemTime) -> Pin<Box<dyn Future<Output = Option<u64>> + Send>> {
        Box::pin(std::future::ready(Some(7)))
    }

    fn failing(_: u32, _: SystemTime) -> Pin<Box<dyn Future<Output = Option<u64>> + Send>> {
        Box::pin(std::future::ready(None))
    }

    fn vanishing(_: u32, _: SystemTime) -> Pin<Box<dyn Future<Output = Option<u64>> + Send>> {
        static READS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let read = READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Box::pin(std::future::ready(Some(read).filter(|read| *read < 2)))
    }

    #[tokio::test]
    async fn claude_runner_renews_a_silent_command_only_while_its_processes_gain_cpu_time() {
        let frames = [
            r#"{"type":"system","subtype":"init","session_id":"expected"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"tool-1","name":"Bash","input":{"command":"make"}}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"tool-1","name":"Read","input":{"file_path":"x"}}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tool-1","content":"ok"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"reply"}]}}"#,
            r#"{"type":"result","is_error":false}"#,
        ];
        let cut_at_tool_limit = Some(Duration::from_secs(2));
        let mut wrong = Vec::new();
        for (name, tool, work, command_cpu, completes, cut) in [
            (
                "gaining command",
                "$2",
                "sleep 4.5",
                gaining as CommandCpuRead,
                true,
                None,
            ),
            (
                "constant command",
                "$2",
                "sleep 4.5",
                constant,
                false,
                cut_at_tool_limit,
            ),
            (
                "unreadable command",
                "$2",
                "sleep 4.5",
                failing,
                false,
                cut_at_tool_limit,
            ),
            (
                "gaining tool without a command",
                "$3",
                "sleep 4.5",
                gaining,
                false,
                cut_at_tool_limit,
            ),
            (
                "command whose processes vanish",
                "$2",
                "sleep 4.5",
                vanishing,
                false,
                None,
            ),
            (
                "busy process",
                "$2",
                "(while :; do :; done) & busy=$!; sleep 4.5; kill $busy",
                read_command_cpu,
                true,
                None,
            ),
            (
                "idle process",
                "$2",
                "sleep 4.5",
                read_command_cpu,
                false,
                cut_at_tool_limit,
            ),
        ] {
            let mut command = Command::new("/bin/sh");
            command
                .arg("-c")
                .arg(format!(
                    r#"IFS= read -r input; printf '%s\n' "$1" "{tool}"; {work}; printf '%s\n' "$4" "$5" "$6""#
                ))
                .arg("claude-test")
                .args(frames)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped());
            let process =
                omb_backend::engine::probe_process::ProbeProcess::spawn(&mut command).unwrap();
            let startup = EngineInput {
                bytes: b"start\n".to_vec(),
                message_id: None,
                timeout: Duration::from_secs(10),
                output_max: 64 * 1024,
                persist_session: |_: &str, _| std::future::ready(Ok(())),
            };
            let watchdog = ClaudeWatchdog {
                inactivity: Duration::from_secs(1),
                tool: Duration::from_secs(2),
                exit: Duration::from_secs(3),
                check: Duration::from_millis(250),
                command_cpu,
            };
            let started = Instant::now();
            let end = read_spawned_claude_reply(
                process,
                "expected",
                (startup, Some(watchdog)),
                TurnHooks::default(),
                std::future::pending(),
                |_| std::future::ready(Ok(())),
            )
            .await;
            let elapsed = started.elapsed();
            let completed = match end {
                Ok(EngineEnd::Completed(_)) => true,
                Err(error) if error.kind() == io::ErrorKind::TimedOut => false,
                other => panic!("{name}: {:?}", other.err()),
            };
            let late =
                cut.is_some_and(|cut| elapsed < cut || elapsed > cut + Duration::from_millis(700));
            if completed != completes || late {
                wrong.push((name, completed, elapsed));
            }
        }
        assert_eq!(wrong, Vec::new());
    }

    async fn busy_command_turn(
        pid_file: &std::path::Path,
        stop_after: Duration,
    ) -> (io::Result<EngineEnd>, Duration) {
        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg(format!(
                r#"IFS= read -r input; printf '%s\n' "$1" "$2"; (while :; do :; done) & echo $! > '{}'; sleep 30"#,
                pid_file.display()
            ))
            .arg("claude-test")
            .args([
                r#"{"type":"system","subtype":"init","session_id":"expected"}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"tool-1","name":"Bash","input":{"command":"make"}}]}}"#,
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        let process =
            omb_backend::engine::probe_process::ProbeProcess::spawn(&mut command).unwrap();
        let started = Instant::now();
        let end = read_spawned_claude_reply(
            process,
            "expected",
            (
                EngineInput {
                    bytes: b"start\n".to_vec(),
                    message_id: None,
                    timeout: Duration::from_secs(30),
                    output_max: 64 * 1024,
                    persist_session: |_: &str, _| std::future::ready(Ok(())),
                },
                Some(ClaudeWatchdog {
                    inactivity: Duration::from_secs(1),
                    tool: Duration::from_secs(2),
                    exit: Duration::from_secs(3),
                    check: Duration::from_millis(250),
                    command_cpu: read_command_cpu,
                }),
            ),
            TurnHooks::default(),
            tokio::time::sleep(stop_after),
            |_| std::future::ready(Ok(())),
        )
        .await;
        (end, started.elapsed())
    }

    fn alive(pid: i32) -> bool {
        rustix::process::Pid::from_raw(pid)
            .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
    }

    #[tokio::test]
    async fn stop_ends_a_turn_the_cpu_watchdog_keeps_renewing_and_no_process_of_it_survives() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("busy.pid");
        let (end, elapsed) = busy_command_turn(&pid_file, Duration::from_secs(4)).await;
        assert!(
            matches!(end, Ok(EngineEnd::Stopped(None))),
            "{:?}",
            end.err()
        );
        assert!(elapsed < Duration::from_secs(8), "{elapsed:?}");
        let busy: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        for _ in 0..30 {
            if !alive(busy) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("a busy process of the stopped turn is still running");
    }

    #[tokio::test]
    async fn claude_runner_closes_input_after_the_final_result() {
        check_session_confirmation(false).await;
    }

    #[tokio::test]
    async fn claude_runner_withholds_reply_on_session_persistence_failure() {
        check_session_confirmation(true).await;
    }

    #[tokio::test]
    async fn claude_runner_stops_while_waiting_for_the_workspace_lock() {
        let workspace = tokio::sync::Mutex::new(());
        let held = workspace.lock().await;
        let workspace = &workspace;
        let (waiting, stop) = tokio::sync::oneshot::channel();
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                "IFS= read -r input; printf '%s\n' \"$1\"; read -r extra",
                "claude-test",
                r#"{"type":"system","subtype":"init","session_id":"expected"}"#,
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        let result = read_claude_reply(
            &mut command,
            "expected",
            EngineInput {
                bytes: b"start\n".to_vec(),
                message_id: None,
                timeout: Duration::from_secs(5),
                output_max: 64 * 1024,
                persist_session: |_: &str, _| async move {
                    waiting.send(()).unwrap();
                    let _guard = workspace.lock().await;
                    panic!("session committed while the workspace lock was held");
                },
            },
            TurnHooks::default(),
            async { stop.await.unwrap() },
            |_| async { panic!("reply emitted before the session was persisted") },
        )
        .await;
        assert!(matches!(result, Ok(EngineEnd::Stopped(_))));
        drop(held);
    }

    #[tokio::test]
    async fn claude_runner_stops_while_a_delta_observer_is_pending() {
        let (entered, stop) = tokio::sync::oneshot::channel();
        let mut entered = Some(entered);
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                "IFS= read -r input; printf '%s\n' \"$@\"; read -r extra",
                "claude-test",
                r#"{"type":"system","subtype":"init","session_id":"expected"}"#,
                r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"partial"}}}"#,
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        let reply = read_claude_reply(
            &mut command,
            "expected",
            EngineInput {
                bytes: b"start\n".to_vec(),
                message_id: None,
                timeout: Duration::from_secs(5),
                output_max: 64 * 1024,
                persist_session: |_: &str, _| std::future::ready(Ok(())),
            },
            TurnHooks::default(),
            async { stop.await.unwrap() },
            |event| {
                assert!(matches!(event, EngineText::Delta(text) if text == "partial"));
                let entered = entered.take().unwrap();
                async move {
                    entered.send(()).unwrap();
                    std::future::pending::<io::Result<()>>().await
                }
            },
        );
        let result = tokio::time::timeout(Duration::from_secs(2), reply)
            .await
            .expect("Stop must interrupt the pending delta observer");
        assert!(matches!(result, Ok(EngineEnd::Stopped(_))));
    }

    #[tokio::test]
    async fn claude_runner_persists_session_before_reply_and_node_reopens_it() {
        use omb_backend::engine::claude_invocation::{
            ApprovalMode, BotRecord, ClaudeInstance, Host, SystemPrompt, ThreadRecord, TurnContext,
            TurnRequest,
        };
        use omb_backend::workspace_lease::WorkspaceLease;
        use serde_json::{Value, json};

        let workspace = tempfile::tempdir().unwrap();
        let node = |operation: &str| -> Value {
            let source = std::env::var_os("OMB_VERIFY_UPSTREAM_SOURCE")
                .expect("run through verification/with-upstream.mjs");
            let output = std::process::Command::new("node")
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap())
                .env("HOME", workspace.path())
                .env("OMB_DATA_DIR", workspace.path())
                .env("OMB_THREAD_ROWS", "off")
                .arg(
                    std::path::PathBuf::from(source)
                        .join("backend/rust/tests/fixtures/task-rollback.mjs"),
                )
                .arg(workspace.path())
                .arg(operation)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            serde_json::from_slice(&output.stdout).unwrap()
        };
        let seed = node("seed-history");
        let bot = seed["bot"].as_str().unwrap();
        let thread = seed["active"].as_str().unwrap();
        let lease = tokio::sync::Mutex::new(WorkspaceLease::acquire(workspace.path()).unwrap());
        let directory = workspace.path().to_str().unwrap().to_owned();
        let request = TurnRequest::from_records(
            &ClaudeInstance {
                instance_id: "claude-local".into(),
                cli: "/bin/sh".into(),
                tools: None,
                disallowed_tools: Vec::new(),
            },
            &Host {
                data_dir: directory.clone(),
                home: directory.clone(),
                env: Default::default(),
                augmented_path: String::new(),
                backend_executable: String::new(),
                engine_tag: None,
                default_approval: ApprovalMode::Ask,
            },
            &BotRecord {
                id: bot.into(),
                ..Default::default()
            },
            &ThreadRecord {
                thread_id: thread.into(),
                ..Default::default()
            },
            TurnContext {
                cwd: directory,
                system: SystemPrompt::Absent,
                text: "hello".into(),
                allow_resume: false,
                has_prior_user_message: false,
                integrations: Default::default(),
                user_skills_dir: None,
                tool_search_setting: None,
                settings_deny: Vec::new(),
                disabled_native_skills: Vec::new(),
            },
            "expected",
        )
        .unwrap();
        assert_eq!(
            request
                .persist_confirmed_session(&*lease.lock().await, "different")
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData,
        );
        use super::super::{
            history::{History, MessageWriter, TurnStart},
            projection,
        };
        let guard = lease.lock().await;
        let history = History::open(&guard).unwrap();
        let (_, _, _, layout) = projection::load_read_only(&guard, &history).unwrap();
        let projection::Layout::Settled(rows) = layout else {
            panic!("expected a settled workspace");
        };
        let writer = MessageWriter::open(&rows, &guard).unwrap();
        let text = "hello".into();
        let send_id = Some("confirmed-session-send");
        let TurnStart::Started(user, created_at) = writer
            .start_bot_turn(&guard, bot, thread, &text, send_id)
            .unwrap()
        else {
            panic!("expected a new request");
        };
        assert!(!created_at.is_empty());
        assert!(matches!(
            writer.start_bot_turn(&guard, bot, thread, &text, send_id).unwrap(),
            TurnStart::Existing(super::super::history::StoredReceipt::Accepted(row))
                if row == user
        ));
        drop(guard);
        let user_id = user["id"].as_str().unwrap();
        let stale = run_session_confirmation(
            Some((&request, &lease)),
            |_| Ok(()),
            |held| writer.ensure_pending_request(held, thread, "superseded-request"),
        )
        .await;
        assert!(matches!(stale, Err(err) if err.to_string() == "lost live request ownership"));
        let guard = lease.lock().await;
        let (_, task) = omb_backend::registry::read_bot_turn_records(&guard, bot, thread).unwrap();
        assert!(task.resume_cursors.is_empty());
        drop(guard);
        let checks = std::cell::Cell::new(0);
        run_session_confirmation(
            Some((&request, &lease)),
            |_| Ok(()),
            |held| {
                checks.set(checks.get() + 1);
                writer.ensure_pending_request(held, thread, user_id)
            },
        )
        .await
        .unwrap();
        assert_eq!(checks.get(), 2);
        drop(lease);

        let reopened = node("inspect-bot-roster");
        let bot = &reopened["bots"][0];
        assert_eq!(bot["resumeCursors"], json!({ "claude-local": "expected" }));
        let task = bot["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|task| task["threadId"] == thread)
            .unwrap();
        assert_eq!(task["resumeCursors"], bot["resumeCursors"]);
        assert_eq!(task["lastInstanceId"], "claude-local");
    }

    async fn check_session_confirmation(fail_persistence: bool) {
        let result = run_session_confirmation(
            None,
            |_| {
                if fail_persistence {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                Ok(())
            },
            |_| Ok(()),
        )
        .await;
        if fail_persistence {
            assert!(
                matches!(result, Err(error) if error.kind() == io::ErrorKind::PermissionDenied)
            );
        } else {
            result.unwrap();
        }
    }

    async fn run_session_confirmation(
        request: Option<(
            &omb_backend::engine::claude_invocation::TurnRequest,
            &tokio::sync::Mutex<omb_backend::workspace_lease::WorkspaceLease>,
        )>,
        persist: impl FnOnce(&str) -> io::Result<()>,
        ensure_pending: impl Fn(&omb_backend::workspace_lease::WorkspaceLease) -> io::Result<()>,
    ) -> io::Result<()> {
        use omb_backend::engine::claude_invocation::{ClaudeInvocation, LaunchFile};

        let launch = tempfile::tempdir().unwrap();
        let settings = launch.path().join("settings.json");
        let invocation = ClaudeInvocation {
            expected_session_id: "expected".into(),
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                r#"test -s "$1" || exit 1
IFS= read -r initialize && [ "$initialize" = '{"type":"control_request"}' ] || exit 1
IFS= read -r user && [ "$user" = '{"type":"user"}' ] || exit 1
printf '%s\n' '{"type":"system","subtype":"init","session_id":"expected"}'
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"reply"}]}}'
printf '%s\n' '{"type":"result","is_error":false,"usage":{"input_tokens":2,"output_tokens":3},"total_cost_usd":0.25}'
if IFS= read -r extra; then exit 1; fi
/bin/sleep 8 &"#
                    .into(),
                "claude-test".into(),
                settings.to_str().unwrap().into(),
            ],
            cwd: launch.path().to_str().unwrap().into(),
            env: Default::default(),
            files: vec![LaunchFile {
                path: settings.to_str().unwrap().into(),
                mode: 0o600,
                contents: "{}".into(),
            }],
            hook_token_file: None,
            stdin: vec![
                r#"{"type":"control_request"}"#.into(),
                r#"{"type":"user"}"#.into(),
            ],
        };
        let capabilities = omb_backend::harness_mcp::Capabilities::default();
        let mut committed = Vec::new();
        let confirmed = std::cell::Cell::new(false);
        let observe = |event| {
            match event {
                EngineText::Committed(text) => committed.push(text),
                EngineText::Delta(_) => {}
            }
            std::future::ready(Ok(()))
        };
        let timeout = Duration::from_secs(5);
        let output_max = 64 * 1024;
        let result = if let Some((request, lease)) = request {
            let prepared = invocation.prepare_launch(launch, &capabilities, request)?;
            run_prepared(
                prepared,
                lease,
                |held, _| ensure_pending(held),
                PreparedTurnLimits {
                    timeout,
                    output_max,
                    watchdog: None,
                },
                (std::future::pending(), TurnHooks::default()),
                (|_, _| Ok(()), |_, _| {}),
                observe,
            )
            .await
        } else {
            invocation.write_launch_files(&launch)?;
            read_claude_reply(
                &mut invocation.command(),
                &invocation.expected_session_id,
                EngineInput {
                    bytes: invocation.startup_bytes(),
                    message_id: None,
                    timeout,
                    output_max,
                    persist_session: |session: &str, _| {
                        assert_eq!(session, "expected");
                        assert!(!confirmed.replace(true));
                        std::future::ready(persist(session))
                    },
                },
                TurnHooks::default(),
                std::future::pending(),
                observe,
            )
            .await
        };
        let result = result.inspect_err(|_| assert!(committed.is_empty()))?;
        let EngineEnd::Completed(completion) = result else {
            panic!("Claude turn stopped");
        };
        let usage = completion.usage.unwrap();
        assert_eq!((usage.input, usage.output), (2, 3));
        assert_eq!(completion.cost, Some(0.25));
        assert_eq!(committed, ["reply"]);
        Ok(())
    }
}
