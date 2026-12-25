//! Runs a turn's state machine over one engine process.

use super::core::{Core, Out, Setup};
use super::preview::redact_text;
use super::spec::{Launch, McpFile, Spec};
use super::text::slice_utf16;
use super::{Config, Control, Decision, Handle, Host, Respond, Sink, Turn, env, pi};
use crate::engine::claude_invocation::Entries;
use crate::engine::probe_process::ProbeProcess;
use regex::Regex;
use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashSet, VecDeque},
    io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, LazyLock, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::{mpsc, oneshot},
    time::Instant,
};

const MAX_LINE: usize = 64 * 1024 * 1024;
const PARTIAL_STDERR: usize = 64 * 1024;
const TERMINATE_GRACE: Duration = Duration::from_secs(5);
const DEFAULT_IDLE_MS: u64 = 15 * 60_000;

/// One turn's protocol, fed with what the engine prints and what the person does.
pub(super) trait Machine: Send {
    fn start(&mut self, now: u64);
    fn message(&mut self, message: Value, now: u64);
    fn tick(&mut self, now: u64);
    fn next_deadline(&self) -> Option<u64>;
    fn interrupt(&mut self, now: u64);
    fn respond(
        &mut self,
        request_id: &str,
        decision: Decision,
        text: Option<&str>,
        now: u64,
    ) -> Respond;
    fn exit(&mut self, how: &str, detail: &str);
    fn take(&mut self) -> Vec<Out>;
    fn finished(&self) -> bool;
}

static EVENTS: AtomicU64 = AtomicU64::new(0);

pub(super) struct Shared {
    host: Host,
    spec: &'static Spec,
    config: Config,
    active: Mutex<HashSet<String>>,
}

impl Shared {
    pub fn new(host: Host, spec: &'static Spec, config: Config) -> Self {
        Self {
            host,
            spec,
            config,
            active: Mutex::default(),
        }
    }

    pub fn active_threads(&self) -> HashSet<String> {
        self.active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

struct Running {
    shared: Arc<Shared>,
    thread: String,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.shared
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.thread);
    }
}

/// Node's `splitCliString`: words, with quoted spans kept whole.
pub(super) fn split_cli(cli: &str) -> Vec<String> {
    let cli = cli.trim();
    if cli.contains(' ') && Path::new(cli).exists() {
        return vec![cli.to_owned()];
    }
    let (mut words, mut word, mut quote) = (Vec::new(), String::new(), None);
    for c in cli.chars() {
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) => word.push(c),
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c.is_whitespace() => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            None => word.push(c),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// The idle limit Node reads from the server's environment.
fn idle_ms(env: &Entries<String>) -> u64 {
    match env.get("OPENMAUS_ACP_PROMPT_IDLE_TIMEOUT_MS") {
        None => DEFAULT_IDLE_MS,
        Some(raw) => raw.trim().parse::<u64>().unwrap_or(0),
    }
}

struct Emitter {
    spec: &'static Spec,
    instance: String,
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
            json!(format!("ev-acp-{}-{count}", now.as_millisecond())),
        );
        event.insert("provider".into(), json!(self.spec.kind));
        if self.spec.kind == pi::SPEC.kind {
            event.insert("providerInstanceId".into(), json!(self.instance));
        }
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

    /// A turn that ends before any process runs.
    fn unsent(&self, message: &str, reason: &str) {
        self.emit(json!({"type": "turn.started"}));
        self.emit(
            json!({"type": "runtime.error", "message": message, "setup": true, "unsent": true}),
        );
        self.emit(json!({"type": "turn.completed", "ok": false, "stopReason": reason, "cost": null, "unsent": true}));
    }
}

/// The MCP servers of an engine that reads them from a file. The file holds the servers' tokens: it is private to
/// this user and removed with the turn.
pub(super) fn mcp_file(
    spec: &Spec,
    servers: &[Value],
) -> io::Result<Option<tempfile::NamedTempFile>> {
    let shape = spec.mcp_file;
    if shape == McpFile::No {
        return Ok(None);
    }
    let mut named = Map::new();
    for server in servers {
        let env: Map<String, Value> = server["env"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|pair| Some((pair["name"].as_str()?.to_owned(), pair["value"].clone())))
            .collect();
        let (command, args) = (&server["command"], &server["args"]);
        let entry = match shape {
            _ if spec.kind == pi::SPEC.kind => {
                json!({"command": command, "args": args, "env": env})
            }
            McpFile::Flag => {
                json!({"type": "local", "command": command, "args": args, "env": env, "tools": ["*"]})
            }
            _ => {
                json!({"transport": {"type": "stdio", "command": command, "args": args, "env": env}})
            }
        };
        named.insert(
            server["name"].as_str().unwrap_or_default().to_owned(),
            entry,
        );
    }
    let file = tempfile::Builder::new()
        .prefix("omb-acp-mcp-")
        .suffix(".json")
        .tempfile()?;
    let config = if spec.kind == pi::SPEC.kind {
        pi::mcp_config(named)
    } else {
        json!({"mcpServers": named})
    };
    serde_json::to_writer(file.as_file(), &config)?;
    Ok(Some(file))
}

struct Prepared {
    program: String,
    args: Vec<String>,
    env: Entries<String>,
    cwd: String,
    saved_model: Option<String>,
    cli_args: Vec<String>,
    /// The session file a Pi launch resumes.
    session: Option<PathBuf>,
}

/// Every refusal that is decided before a process starts.
fn prepare(shared: &Shared, turn: &Turn) -> Result<Prepared, String> {
    let (spec, host) = (shared.spec, &shared.host);
    // Security: while bots must ask, no other level reaches an engine.
    if turn.approval_mode.as_deref() != Some("ask") {
        return Err(format!("{} runs only at the Ask level for now.", spec.name));
    }
    if !spec.asks && !host.unasked_commands {
        return Err(format!(
            "{} runs some commands without asking, so it is not run by this server yet.",
            spec.name
        ));
    }
    if turn
        .model
        .as_deref()
        .is_some_and(|model| model.contains("::"))
    {
        return Err("A local model is not supported by this driver yet.".into());
    }
    let cli = shared.config.cli.as_deref().unwrap_or(spec.cli);
    let mut words = split_cli(cli).into_iter();
    let program = words.next().ok_or("This engine needs a command to run.")?;
    let cli_args: Vec<String> = words.collect();
    let cwd = turn
        .cwd
        .clone()
        .or_else(|| shared.config.workspace.clone())
        .unwrap_or_else(|| host.home.to_string_lossy().into_owned());
    if !Path::new(&cwd).is_absolute() {
        return Err("The working folder must be an absolute path.".into());
    }
    let mut env = env::child_env(host, spec);
    let saved_model = (spec.env)(&mut env, host, &cli_args);
    let mut session = None;
    let args = if spec.kind == pi::SPEC.kind {
        let extension = host
            .pi_extension
            .as_deref()
            .ok_or("Pi's MCP extension is not installed with this server.")?;
        let dir = pi::session_dir(&host.data_dir, &host.instance_id, turn);
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .map_err(|_| "Pi's session folder could not be made.")?;
        session = pi::session_path(&dir, turn.resume_cursor.as_deref());
        pi::args(&dir, session.as_deref(), turn, extension)
    } else {
        (spec.args)(&Launch {
            turn,
            env: &env,
            saved_model: saved_model.as_deref(),
        })
    };
    Ok(Prepared {
        program,
        args,
        env,
        cwd,
        saved_model,
        cli_args,
        session,
    })
}

pub(super) fn send_turn(shared: &Arc<Shared>, turn: Turn, sink: Sink) -> Result<Handle, String> {
    if !turn.images.is_empty() && !shared.spec.images {
        return Err(format!(
            "{} can't be sent pictures by this driver yet.",
            shared.spec.name
        ));
    }
    let prepared = prepare(shared, &turn)?;
    let running = {
        let mut active = shared.active.lock().unwrap_or_else(PoisonError::into_inner);
        if !active.insert(turn.thread_id.clone()) {
            return Err("a turn is already running on this thread".into());
        }
        Running {
            shared: shared.clone(),
            thread: turn.thread_id.clone(),
        }
    };
    let turn_id = uuid::Uuid::new_v4().to_string();
    let (control, ctl) = mpsc::unbounded_channel();
    let (done_tx, done) = oneshot::channel();
    let pid = Arc::new(Mutex::new(None));
    let handle = Handle {
        turn_id: turn_id.clone(),
        control,
        pid: pid.clone(),
        done,
    };
    let emitter = Emitter {
        spec: shared.spec,
        instance: shared.host.instance_id.clone(),
        thread: turn.thread_id.clone(),
        turn: turn_id,
        sink,
    };
    if let Some(note) = (shared.spec.signed_out)(&prepared.env, &shared.host, &prepared.cli_args) {
        emitter.unsent(note, "auth_required");
        let _ = done_tx.send(());
        return Ok(handle);
    }
    let shared = shared.clone();
    tokio::spawn(async move {
        run(&shared, turn, prepared, emitter, ctl, pid).await;
        drop(running);
        let _ = done_tx.send(());
    });
    Ok(handle)
}

async fn run(
    shared: &Shared,
    turn: Turn,
    mut prepared: Prepared,
    emitter: Emitter,
    mut ctl: mpsc::UnboundedReceiver<Control>,
    pid: Arc<Mutex<Option<u32>>>,
) {
    let spec = shared.spec;
    let mut pictures = Vec::new();
    for image in &turn.images {
        match crate::codex::images::read(image).await {
            Ok(data) => {
                pictures.push(json!({"type": "image", "data": data, "mimeType": image.mime}))
            }
            Err(words) => return emitter.unsent(&words, "rpc_error"),
        }
    }
    let file = match mcp_file(spec, &turn.mcp) {
        Ok(file) => file,
        Err(_) => {
            return emitter.unsent(
                "The engine's tool configuration could not be written.",
                "setup_required",
            );
        }
    };
    let mut args = prepared.cli_args.clone();
    if let Some(file) = &file {
        let path = file.path().to_string_lossy().into_owned();
        match spec.mcp_file {
            McpFile::Env(name) => prepared.env.set(name, path),
            McpFile::Flag => {
                args.extend(["--additional-mcp-config".to_owned(), format!("@{path}")])
            }
            McpFile::No => {}
        }
    }
    args.extend(prepared.args);
    if let Some(tag) = &shared.host.engine_tag {
        prepared.env.set("OMB_ENGINE_TAG", tag.clone());
    }
    let mut command = Command::new(&prepared.program);
    command
        .args(&args)
        .env_clear()
        .envs(prepared.env.iter())
        .current_dir(&prepared.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut probe = match ProbeProcess::spawn(&mut command) {
        Ok(probe) => probe,
        Err(error) => {
            let message = match error.kind() {
                io::ErrorKind::NotFound if !Path::new(&prepared.cwd).exists() => format!(
                    "This chat's working folder no longer exists: {}. Choose another folder in the bot's settings, or create it again.",
                    prepared.cwd
                ),
                io::ErrorKind::NotFound => {
                    format!(
                        "`{}` isn't installed, or isn't on this app's PATH",
                        prepared.program
                    )
                }
                io::ErrorKind::PermissionDenied => format!(
                    "`{}` isn't executable — check its file permissions",
                    prepared.program
                ),
                _ => format!("spawn failed: {error}"),
            };
            return emitter.unsent(&message, "setup_required");
        }
    };
    *pid.lock().unwrap_or_else(PoisonError::into_inner) = probe.id();
    let group = probe.id().and_then(|id| Pid::from_raw(id as i32));
    let (Some(mut stdin), Some(mut stdout), Some(mut stderr)) =
        (probe.take_stdin(), probe.take_stdout(), probe.take_stderr())
    else {
        let _ = probe.finish().await;
        return emitter.unsent("The engine's pipes could not be opened.", "setup_required");
    };
    let (writes, mut queued) = mpsc::unbounded_channel::<Vec<u8>>();
    // A process that stops reading must not stop its output being read, so writing has its own task.
    let writer = tokio::spawn(async move {
        while let Some(bytes) = queued.recv().await {
            if stdin.write_all(&bytes).await.is_err() {
                break;
            }
        }
    });
    let started = Instant::now();
    let now = |at: Instant| at.duration_since(started).as_millis() as u64;
    let mut core: Box<dyn Machine> = if spec.kind == pi::SPEC.kind {
        Box::new(pi::Pi::new(turn, prepared.session))
    } else {
        let setup = Setup {
            mcp: turn.mcp.clone(),
            pictures,
            turn,
            env: prepared.env,
            home: shared.host.home.clone(),
            cwd: prepared.cwd,
            saved_model: prepared.saved_model,
            version: shared.host.version.clone(),
            idle_ms: idle_ms(&shared.host.env),
        };
        Box::new(Core::new(spec, setup))
    };
    core.start(0);
    let mut tail = Tail::default();
    let mut line = Vec::new();
    let mut skipping = false;
    let mut chunk = vec![0u8; 64 * 1024];
    let mut error_chunk = vec![0u8; 8 * 1024];
    let (mut stdout_open, mut stderr_open, mut ctl_open) = (true, true, true);
    let mut waiters: Vec<oneshot::Sender<()>> = Vec::new();
    let mut exited = false;
    loop {
        deliver(core.as_mut(), &emitter, &writes);
        if core.finished() {
            break;
        }
        let wake = core
            .next_deadline()
            .map(|at| started + Duration::from_millis(at));
        tokio::select! {
            biased;
            control = ctl.recv(), if ctl_open => match control {
                Some(Control::Interrupt(done)) => {
                    core.interrupt(now(Instant::now()));
                    waiters.push(done);
                }
                Some(Control::Respond { request_id, decision, message, tx }) => {
                    let answer = core.respond(&request_id, decision, message.as_deref(), now(Instant::now()));
                    let _ = tx.send(answer);
                }
                None => ctl_open = false,
            },
            read = stdout.read(&mut chunk), if stdout_open => match read {
                Ok(0) | Err(_) => stdout_open = false,
                Ok(count) => {
                    for part in chunk[..count].split_inclusive(|byte| *byte == b'\n') {
                        let complete = part.ends_with(b"\n");
                        if !skipping {
                            line.extend_from_slice(part);
                        }
                        if line.len() > MAX_LINE {
                            line = Vec::new();
                            skipping = true;
                        }
                        if complete {
                            if !skipping
                                && let Some(message) = std::str::from_utf8(&line)
                                    .ok()
                                    .and_then(|text| crate::json_input::from_str::<Value>(text.trim()).ok())
                            {
                                core.message(message, now(Instant::now()));
                                deliver(core.as_mut(), &emitter, &writes);
                            }
                            line.clear();
                            skipping = false;
                        }
                    }
                }
            },
            read = stderr.read(&mut error_chunk), if stderr_open => match read {
                Ok(0) | Err(_) => stderr_open = false,
                Ok(count) => tail.feed(&error_chunk[..count]),
            },
            () = tokio::time::sleep_until(wake.unwrap_or_else(Instant::now)), if wake.is_some() => {
                core.tick(now(Instant::now()));
            }
            status = probe.cleanup_on_exit(), if !stdout_open => {
                // Both pipes are read to their end first, so the last lines are not lost.
                if stderr_open {
                    let drain = async {
                        while let Ok(count @ 1..) = stderr.read(&mut error_chunk).await {
                            tail.feed(&error_chunk[..count]);
                        }
                    };
                    let _ = tokio::time::timeout(Duration::from_secs(1), drain).await;
                }
                let (how, signal) = match status {
                    Ok(status) => (status.code, status.signal),
                    Err(_) => (None, None),
                };
                let (how, detail) = exit_words(how, signal, &tail.text());
                exited = true;
                core.exit(&how, &detail);
            }
        }
    }
    drop(writes);
    let _ = tokio::time::timeout(Duration::from_secs(1), writer).await;
    if let Some(group) = group.filter(|_| !exited) {
        // The group is signalled only while its leader is unreaped, so the id cannot have been reused.
        let _ = kill_process_group(group, Signal::TERM);
        let _ = tokio::time::timeout(TERMINATE_GRACE, probe.cleanup_on_exit()).await;
    }
    let _ = probe.finish().await;
    *pid.lock().unwrap_or_else(PoisonError::into_inner) = None;
    drop(file);
    for waiter in waiters {
        let _ = waiter.send(());
    }
}

fn deliver(core: &mut dyn Machine, emitter: &Emitter, writes: &mpsc::UnboundedSender<Vec<u8>>) {
    for effect in core.take() {
        match effect {
            Out::Send(message) => {
                let mut bytes = message.to_string().into_bytes();
                bytes.push(b'\n');
                let _ = writes.send(bytes);
            }
            Out::Event(event) => emitter.emit(event),
            Out::Finished => {}
        }
    }
}

fn exit_words(code: Option<i32>, signal: Option<i32>, tail: &str) -> (String, String) {
    let signals = [
        (Signal::ABORT, "SIGABRT", "it stopped itself (abort)"),
        (
            Signal::KILL,
            "SIGKILL",
            "it was killed, often for running out of memory",
        ),
        (Signal::SEGV, "SIGSEGV", "it crashed"),
        (Signal::BUS, "SIGBUS", "it crashed"),
        (
            Signal::ILL,
            "SIGILL",
            "it crashed on an instruction this CPU does not have",
        ),
        (
            Signal::SYS,
            "SIGSYS",
            "it made a system call the sandbox refuses",
        ),
        (Signal::TERM, "SIGTERM", "it was stopped"),
    ];
    let named = signal.and_then(|raw| signals.iter().find(|(known, ..)| known.as_raw() == raw));
    let how = match (named, code) {
        (Some((_, name, _)), _) => (*name).to_owned(),
        (None, Some(code)) => code.to_string(),
        (None, None) => "unexpectedly".to_owned(),
    };
    let words = named.map(|(.., words)| *words).or(match code {
        Some(127) => Some("a program it needs was not found"),
        Some(126) => Some("a program it needs could not be run"),
        _ => None,
    });
    let detail = match (words, tail.is_empty()) {
        (Some(words), false) => format!(": {words}. Last output: {tail}"),
        (Some(words), true) => format!(": {words}"),
        (None, false) => format!(": {tail}"),
        (None, true) => String::new(),
    };
    (how, detail)
}

/// Beyond the credential shapes: what a sign-in prints.
pub(super) fn mask_line(line: &str) -> String {
    static PATTERNS: LazyLock<[(Regex, &str); 4]> = LazyLock::new(|| {
        [
            (r"(?i)\b(https?://[^\s?#<>]+)[?#][^\s<>]*", "${1}?«redacted»"),
            (r"\b(?:ya29\.[\w.-]+|1//[\w.-]{16,}|4/[\w-]{16,}|GOCSPX-[\w-]+)", "«redacted»"),
            (
                r#"(?i)\b((?:code|state|token|secret|password|passwd|verifier|challenge|credential|cookie|session|key|auth)s?["']?\s*(?:=\s*["']?[^\s"',;&]{0,3}|:\s*["']?[^\s"',;&]{0,7}))[^\s"',;&]+"#,
                "${1}«redacted»",
            ),
            (r"[A-Za-z0-9_-]{32,}", "«redacted»"),
        ]
        .map(|(pattern, with)| (Regex::new(pattern).expect("fixed pattern"), with))
    });
    let mut out = redact_text(line);
    for (pattern, with) in PATTERNS.iter() {
        out = pattern.replace_all(&out, *with).into_owned();
    }
    let trimmed = out.trim();
    let cut = slice_utf16(trimmed, 300);
    if cut.len() < trimmed.len() {
        format!("{cut}…")
    } else {
        cut
    }
}

/// The last lines of stderr, masked as each completes; a private key's lines are never kept.
#[derive(Default)]
pub(super) struct Tail {
    partial: Vec<u8>,
    dropping: bool,
    in_key: bool,
    lines: VecDeque<String>,
}

impl Tail {
    pub fn feed(&mut self, bytes: &[u8]) {
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            if !self.dropping {
                self.partial.extend_from_slice(part);
            }
            if self.partial.len() > PARTIAL_STDERR {
                self.partial = Vec::new();
                self.dropping = true;
            }
            if part.ends_with(b"\n") {
                let line = std::mem::take(&mut self.partial);
                self.note(&String::from_utf8_lossy(&line));
                self.dropping = false;
            }
        }
    }

    fn note(&mut self, line: &str) {
        let marker = line.contains("PRIVATE KEY-----");
        if marker && line.contains("-----BEGIN ") {
            self.in_key = !line.contains("-----END ");
            return;
        }
        if self.in_key {
            self.in_key = !(marker && line.contains("-----END "));
            return;
        }
        let masked = mask_line(line);
        if !masked.is_empty() {
            self.lines.push_back(masked);
            if self.lines.len() > 3 {
                self.lines.pop_front();
            }
        }
    }

    pub fn text(&mut self) -> String {
        let rest = std::mem::take(&mut self.partial);
        if !rest.is_empty() {
            self.note(&String::from_utf8_lossy(&rest));
        }
        self.lines.iter().cloned().collect::<Vec<_>>().join(" | ")
    }
}
