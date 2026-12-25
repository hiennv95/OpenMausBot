use super::core::{
    Closed, Core, Effect, Failure, LoginWatch, Relaunch, Respond, SteerOutcome, fields_of,
};
use super::errors::{self, Route};
use super::json::Fields;
use super::login::{Logins, Present};
use super::text::trim;
use super::warm::{Contract, Kept, Warm};
use super::{
    Config, Control, Handle, Host, Sink, Turn, args, home, instructions, mcp, recovery, skills,
};
use crate::engine::probe_process::ProbeProcess;
use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::{Map, Value, json};
use std::{
    collections::HashSet,
    io,
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{ChildStderr, ChildStdout, Command},
    sync::{Notify, mpsc, oneshot},
    time::sleep_until,
};

const MAX_ATTEMPTS: u32 = 3;
const BACKOFF_MS: [f64; 3] = [1_000.0, 3_000.0, 8_000.0];
const SETTLE_POLL: Duration = Duration::from_millis(15);
pub(super) const TERMINATE_GRACE: Duration = Duration::from_secs(5);
pub(super) const KILL_GRACE: Duration = Duration::from_secs(1);
const RELAUNCH_EXIT_WAIT: Duration = Duration::from_secs(30);
const STARTUP_RPC: Duration = Duration::from_secs(180);
const RPC: Duration = Duration::from_secs(60);
pub(super) const MAX_LINE: usize = 64 * 1024 * 1024;
/// `STATIC_CODEX_MODELS.default`: the model whose provider decides the route when a turn names none.
const DEFAULT_MODEL: &str = "gpt-5.6-sol";

static EVENTS: AtomicU64 = AtomicU64::new(0);

pub(super) struct Shared {
    host: Host,
    config: Config,
    active: Mutex<HashSet<String>>,
    logins: Arc<Logins>,
    warm: Option<Arc<Warm>>,
}

impl Shared {
    pub fn new(host: Host, config: Config) -> Self {
        Self {
            host,
            config,
            active: Mutex::default(),
            logins: Arc::default(),
            warm: None,
        }
    }

    pub fn keep_in(&mut self, warm: Arc<Warm>) {
        self.warm = Some(warm);
    }

    pub fn active_threads(&self) -> HashSet<String> {
        self.active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn child_env(&self) -> crate::engine::claude_invocation::Entries<String> {
        args::child_env(
            &self.host.env,
            &self.host.instance_env,
            &self.host.augmented_path,
            None,
        )
    }
}

/// A conversation's one running turn, held from before the turn's first wait until it ends.
struct Running {
    shared: Arc<Shared>,
    thread: String,
}

impl Running {
    fn claim(shared: &Arc<Shared>, thread: &str) -> Result<Self, String> {
        let claimed = shared
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(thread.to_owned());
        if !claimed {
            return Err("a turn is already running on this thread".into());
        }
        Ok(Self {
            shared: shared.clone(),
            thread: thread.to_owned(),
        })
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.shared
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.thread);
    }
}

fn base36(mut value: u64) -> String {
    if value == 0 {
        return "0".into();
    }
    let mut digits = Vec::new();
    while value > 0 {
        digits.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(value % 36) as usize]);
        value /= 36;
    }
    digits.reverse();
    String::from_utf8(digits).unwrap_or_default()
}

fn event_id() -> String {
    let ms = jiff::Timestamp::now().as_millisecond().max(0) as u64;
    format!(
        "ev-{}-{}",
        base36(ms),
        base36(EVENTS.fetch_add(1, Ordering::Relaxed))
    )
}

fn random_unit() -> f64 {
    let mut bytes = [0u8; 8];
    let _ = getrandom::fill(&mut bytes);
    (u64::from_le_bytes(bytes) >> 11) as f64 / (1u64 << 53) as f64
}

fn backoff_ms(attempt: u32) -> u64 {
    let base = BACKOFF_MS[(attempt as usize).min(BACKOFF_MS.len() - 1)];
    let jitter = base * 0.25;
    (base - jitter + random_unit() * jitter * 2.0 + 0.5).floor() as u64
}

fn rpc_timeout(method: &str) -> Duration {
    match method {
        "initialize" | "config/read" | "thread/start" | "thread/resume" | "thread/unarchive"
        | "turn/start" => STARTUP_RPC,
        _ => RPC,
    }
}

fn signal_name(raw: i32) -> String {
    [
        (Signal::HUP, "SIGHUP"),
        (Signal::INT, "SIGINT"),
        (Signal::QUIT, "SIGQUIT"),
        (Signal::ILL, "SIGILL"),
        (Signal::ABORT, "SIGABRT"),
        (Signal::BUS, "SIGBUS"),
        (Signal::FPE, "SIGFPE"),
        (Signal::KILL, "SIGKILL"),
        (Signal::USR1, "SIGUSR1"),
        (Signal::SEGV, "SIGSEGV"),
        (Signal::USR2, "SIGUSR2"),
        (Signal::PIPE, "SIGPIPE"),
        (Signal::ALARM, "SIGALRM"),
        (Signal::TERM, "SIGTERM"),
    ]
    .into_iter()
    .find(|(signal, _)| signal.as_raw() == raw)
    .map_or_else(|| format!("SIG{raw}"), |(_, name)| name.to_owned())
}

fn describe_spawn_failure(error: &io::Error, cli: &str, cwd: &str) -> Fields {
    let code = error.raw_os_error();
    let shortage = [
        rustix::io::Errno::AGAIN,
        rustix::io::Errno::MFILE,
        rustix::io::Errno::NFILE,
        rustix::io::Errno::NOMEM,
    ]
    .into_iter()
    .find(|errno| Some(errno.raw_os_error()) == code);
    let message = if let Some(errno) = shortage {
        let name = match errno {
            rustix::io::Errno::AGAIN => "EAGAIN",
            rustix::io::Errno::MFILE => "EMFILE",
            rustix::io::Errno::NFILE => "ENFILE",
            _ => "ENOMEM",
        };
        return fields_of(json!({
            "message": format!("There is no room to start another program ({name}), so this task could not run. Nothing was sent to the AI. It starts again by itself when there is room."),
            "text": {"key": "chat.notice.outOfProcesses", "params": {"code": name}},
            "setup": false,
        }));
    } else if error.kind() == io::ErrorKind::NotFound {
        if !std::path::Path::new(cwd).exists() {
            return fields_of(
                json!({"message": format!("This chat's working folder no longer exists: {cwd}. Choose another folder in the bot's settings, or create it again."), "setup": false}),
            );
        }
        return fields_of(
            json!({"message": format!("`{cli}` isn't installed, or isn't on this app's PATH"), "setup": true}),
        );
    } else if error.kind() == io::ErrorKind::PermissionDenied {
        return fields_of(
            json!({"message": format!("`{cli}` isn't executable — check its file permissions"), "setup": true}),
        );
    } else {
        format!("spawn failed: {error}")
    };
    fields_of(json!({"message": message, "setup": false}))
}

fn selection_route(model: Option<&str>) -> Route {
    let id = model.filter(|id| !id.is_empty()).unwrap_or(DEFAULT_MODEL);
    if args::decode_selection(Some(id)).provider.as_deref() == Some("openai") {
        Route::Own
    } else {
        Route::Other
    }
}

fn with_trailing_clock(text: &str) -> String {
    const LEAD: &str = "Current time when this message was sent: ";
    if !text.starts_with(LEAD) {
        return text.to_owned();
    }
    let Some(at) = text.find("\n\n") else {
        return text.to_owned();
    };
    let rest = &text[at + 2..];
    if rest.is_empty() {
        text.to_owned()
    } else {
        format!("{rest}\n\n{}", &text[..at])
    }
}

/// Refuses whole a turn whose servers config.toml may already declare; config.toml is read only when the turn brings servers.
fn check_mcp(
    env: &crate::engine::claude_invocation::Entries<String>,
    home: &std::path::Path,
    turn: &Turn,
) -> Result<(), String> {
    if turn.custom_mcp.is_empty() {
        return Ok(());
    }
    let text = home::codex_home(env, home)
        .and_then(|home| std::fs::read(home.join("config.toml")).ok())
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    let declared = mcp::config_names(&text)?;
    mcp::check(&turn.custom_mcp, &declared)
}

pub(super) async fn send_turn(
    shared: &Arc<Shared>,
    turn: Turn,
    sink: Sink,
) -> Result<Handle, String> {
    args::check_cli(&shared.config.cli)?;
    let provider_args = args::selected_provider_args(turn.model.as_deref())?;
    let mode = turn.approval_mode.clone().unwrap_or_else(|| {
        if shared.config.full_auto {
            "full"
        } else {
            "ask"
        }
        .to_owned()
    });
    let approval = args::named_approval(&mode)?;
    let route = selection_route(turn.model.as_deref());
    let env = shared.child_env();
    check_mcp(&env, &shared.host.home, &turn)?;
    let running = Running::claim(shared, &turn.thread_id)?;
    let signed_out = route == Route::Own
        && shared
            .logins
            .check(&shared.config.cli, &env, &shared.host.home)
            .await
            == Present::Missing;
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
    let mut runner = Runner {
        shared: shared.clone(),
        cwd: turn
            .cwd
            .clone()
            .unwrap_or_else(|| shared.host.home.to_string_lossy().into_owned()),
        command_cwd: std::fs::canonicalize(
            turn.cwd
                .clone()
                .unwrap_or_else(|| shared.host.home.to_string_lossy().into_owned()),
        )
        .ok()
        .map(|path| path.to_string_lossy().into_owned()),
        turn,
        provider_args,
        approval,
        mode,
        route,
        turn_id,
        sink,
        ctl,
        pid,
        stop_requested: false,
        announced: false,
        race_retried: false,
        recovered: false,
        dropped: None,
        ctl_open: true,
        waiters: Vec::new(),
    };
    if signed_out {
        runner.emit(fields_of(json!({"type": "turn.started"})));
        runner.emit(fields_of(
            json!({"type": "runtime.error", "message": errors::not_signed_in(), "setup": true}),
        ));
        runner.emit(fields_of(json!({"type": "turn.completed", "ok": false, "stopReason": "auth_required", "cost": null, "unsent": true})));
        let _ = done_tx.send(());
        return Ok(handle);
    }
    tokio::spawn(async move {
        runner.run().await;
        drop(running);
        let _ = done_tx.send(());
    });
    Ok(handle)
}

struct Runner {
    shared: Arc<Shared>,
    turn: Turn,
    provider_args: Vec<String>,
    approval: args::Approval,
    mode: String,
    route: Route,
    cwd: String,
    command_cwd: Option<String>,
    turn_id: String,
    sink: Sink,
    ctl: mpsc::UnboundedReceiver<Control>,
    pid: Arc<Mutex<Option<u32>>>,
    stop_requested: bool,
    /// The turn's start was told already, so a relaunch does not tell it again.
    announced: bool,
    race_retried: bool,
    recovered: bool,
    dropped: Option<&'static str>,
    ctl_open: bool,
    waiters: Vec<oneshot::Sender<()>>,
}

pub(super) struct Exit {
    pub(super) code: Option<i32>,
    pub(super) signal: Option<i32>,
}

pub(super) struct Process {
    pub(super) pid: Option<u32>,
    pub(super) stdin: mpsc::UnboundedSender<Vec<u8>>,
    pub(super) unwritten: Arc<AtomicUsize>,
    pub(super) written: Arc<Notify>,
    pub(super) stdout: ChildStdout,
    pub(super) stderr: ChildStderr,
    pub(super) exit_rx: oneshot::Receiver<Option<Exit>>,
    pub(super) group: Option<Pid>,
    pub(super) stdout_open: bool,
    pub(super) stderr_open: bool,
    pub(super) exit: Option<Exit>,
    pub(super) line: Vec<u8>,
    pub(super) terminate: Option<Terminate>,
    pub(super) terminate_failed: bool,
}

pub(super) struct Terminate {
    pub(super) deadline: Instant,
    pub(super) killed: bool,
}

enum StopPhase {
    Idle,
    AwaitReply,
    Grace(Instant),
    Done,
}

enum End {
    Done,
    Retry(u32),
}

struct Attempt {
    number: u32,
    core: Core,
    process: Option<Process>,
    stop_phase: StopPhase,
    terminate_after: Option<Instant>,
    relaunch: Option<Relaunch>,
    closed_handled: bool,
    completed: bool,
    compaction_handled: bool,
    mounted: mcp::Mounted,
    wait_until: Option<Instant>,
    /// The kept process this launch took over, until the handshake reads what it carried.
    reused: Option<Carried>,
    contract: Option<Contract>,
    /// Set once the turn was asked for: what a later turn needs if this process is kept.
    keepable: Option<Keepable>,
}

struct Carried {
    native: String,
    config: Value,
    approval: args::Approval,
    thread_path: Value,
}

struct Keepable {
    config: Value,
    approval: args::Approval,
    thread_path: Value,
}

impl Runner {
    /// The login file's stamp now, when Codex's own ChatGPT login is stored there (the person's home, as before the link).
    fn login_mark(&self) -> Arc<dyn Fn() -> Option<String> + Send + Sync> {
        let (logins, cli, env, home) = (
            self.shared.logins.clone(),
            self.shared.config.cli.clone(),
            self.shared.child_env(),
            self.shared.host.home.clone(),
        );
        Arc::new(move || logins.mark(&cli, &env, &home))
    }

    fn emit(&self, fields: Fields) {
        let mut event = Fields::new();
        event.insert("eventId".into(), json!(event_id()));
        event.insert("provider".into(), json!("codex"));
        event.insert("threadId".into(), json!(self.turn.thread_id));
        event.insert("turnId".into(), json!(self.turn_id));
        event.insert(
            "createdAt".into(),
            json!(
                jiff::Timestamp::now()
                    .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
                    .to_string()
            ),
        );
        event.extend(fields);
        (self.sink)(Value::Object(event));
    }

    async fn run(&mut self) {
        let mut attempt = 0;
        loop {
            match self.attempt(attempt).await {
                End::Done => break,
                End::Retry(next) => attempt = next,
            }
        }
        for waiter in self.waiters.drain(..) {
            let _ = waiter.send(());
        }
    }

    fn drain(&mut self, run: &mut Attempt) {
        let effects = std::mem::take(&mut run.core.effects);
        for effect in effects {
            match effect {
                Effect::Emit(fields) => self.emit(fields),
                Effect::Write(message) => {
                    if let Some(process) = &run.process {
                        let mut bytes = message.to_string().into_bytes();
                        bytes.push(b'\n');
                        process.unwritten.fetch_add(1, Ordering::SeqCst);
                        let _ = process.stdin.send(bytes);
                    }
                }
            }
        }
    }

    fn spawn(
        &self,
        argv: Vec<String>,
        env: &crate::engine::claude_invocation::Entries<String>,
    ) -> io::Result<Process> {
        let process = spawn_process(&self.shared.config.cli, argv, env, &self.cwd)?;
        *self
            .pid
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = process.pid;
        Ok(process)
    }

    fn start_terminate(&self, run: &mut Attempt) {
        let Some(process) = run.process.as_mut() else {
            return;
        };
        if process.exit.is_some()
            || process.terminate.is_some()
            || process.unwritten.load(Ordering::SeqCst) > 0
        {
            return;
        }
        if let Some(group) = process.group {
            let _ = kill_process_group(group, Signal::TERM);
        }
        process.terminate = Some(Terminate {
            deadline: Instant::now() + TERMINATE_GRACE,
            killed: false,
        });
    }

    fn begin_stop(&mut self, run: &mut Attempt, waiter: oneshot::Sender<()>) {
        self.stop_requested = true;
        run.core.stop_requested = true;
        self.waiters.push(waiter);
        let alive = run
            .process
            .as_ref()
            .is_some_and(|process| process.exit.is_none());
        let params = run.core.interrupt_params();
        if !run.core.settled
            && !run.core.interrupt_requested
            && alive
            && let Some(params) = params
        {
            run.core.interrupt_requested = true;
            let grace = self.shared.host.timing.interrupt_grace;
            run.core
                .request("turn/interrupt", params, grace, false, Instant::now());
            run.stop_phase = StopPhase::AwaitReply;
        } else {
            run.stop_phase = StopPhase::Grace(Instant::now());
        }
    }

    fn handle_control(&mut self, run: &mut Attempt, control: Control) {
        let now = Instant::now();
        match control {
            Control::Interrupt(tx) => self.begin_stop(run, tx),
            Control::Steer(text, tx) => run.core.steer(&text, tx, now),
            Control::Respond {
                request_id,
                decision,
                message,
                tx,
            } => run
                .core
                .respond(&request_id, decision, message.as_deref(), tx, now),
        }
    }

    fn after_step(&mut self, run: &mut Attempt) {
        let now = Instant::now();
        if run.core.forget_login {
            run.core.forget_login = false;
            self.shared.logins.forget();
        }
        if let Some(login) = &run.core.login {
            self.race_retried = login.race_retried;
        }
        if let Some(relaunch) = run.core.relaunch_request.take()
            && run.relaunch.is_none()
        {
            run.relaunch = Some(relaunch);
        }
        if run.core.compacted && !run.compaction_handled {
            run.compaction_handled = true;
            if let Some(native) = &run.core.codex_thread_id {
                instructions::note_compaction(
                    &self.shared.host.data_dir,
                    &self.turn.thread_id,
                    native,
                );
            }
        }
        let lead = lead_over(run, now);
        match run.stop_phase {
            StopPhase::AwaitReply if run.core.interrupt_done => {
                run.stop_phase = StopPhase::Grace(now + self.shared.host.timing.interrupt_grace)
            }
            StopPhase::Grace(deadline) if (run.core.settled || now >= deadline) && lead => {
                self.start_terminate(run);
                if run
                    .process
                    .as_ref()
                    .is_none_or(|process| process.terminate.is_some() || process.exit.is_some())
                {
                    run.stop_phase = StopPhase::Done;
                }
            }
            _ => {}
        }
        let keeping = !run.completed && self.keeps(run);
        if run.core.completion.is_some() && !run.completed && lead && !keeping {
            self.start_terminate(run);
        }
        if let Some(process) = run.process.as_mut() {
            if let Some(terminate) = &mut process.terminate
                && process.exit.is_none()
                && now >= terminate.deadline
            {
                if terminate.killed {
                    process.terminate_failed = true;
                } else {
                    if let Some(group) = process.group {
                        let _ = kill_process_group(group, Signal::KILL);
                    }
                    terminate.killed = true;
                    terminate.deadline = now + KILL_GRACE;
                }
            }
            if let Some(exit) = &process.exit
                && !process.stdout_open
                && !process.stderr_open
                && !run.closed_handled
            {
                run.closed_handled = true;
                let signal = exit.signal.map(signal_name);
                match run
                    .core
                    .closed(exit.code, signal.as_deref(), run.number, MAX_ATTEMPTS)
                {
                    Closed::Relaunch(relaunch) => run.relaunch = Some(relaunch),
                    Closed::Settled => {}
                }
            }
        }
        self.drain(run);
        if !run.completed && self.keeps(run) {
            self.keep(run);
        }
        let ended = run
            .process
            .as_ref()
            .is_none_or(|process| process.exit.is_some() || process.terminate_failed);
        if run.core.completion.is_some() && !run.completed && ended {
            if run
                .process
                .as_ref()
                .is_some_and(|process| process.exit.is_none())
            {
                self.emit(fields_of(json!({"type": "runtime.error", "message": "codex did not shut down after termination was requested"})));
            }
            if let Some(done) = run.core.completed_event() {
                self.emit(done);
            }
            run.completed = true;
            for waiter in self.waiters.drain(..) {
                let _ = waiter.send(());
            }
        }
    }

    /// Node keeps a process only after a turn that completed on it, with every MCP server it started still usable.
    fn keeps(&self, run: &Attempt) -> bool {
        let done = run.core.completion.as_ref().is_some_and(|done| done.ok);
        let running = run.process.as_ref().is_some_and(|process| {
            process.exit.is_none() && process.terminate.is_none() && process.stdout_open
        });
        done && running
            && !self.stop_requested
            && run.relaunch.is_none()
            && run.keepable.is_some()
            && run.contract.is_some()
            && run.core.codex_thread_id.is_some()
            && !run.core.startup.any_failed()
            && self.shared.warm.as_ref().is_some_and(|warm| {
                warm.accepts((&self.shared.host.instance_id, &self.turn.thread_id))
            })
    }

    /// Hands the process on before the turn reports its end, so the conversation's next turn finds it.
    fn keep(&mut self, run: &mut Attempt) {
        let (Some(warm), Some(native)) = (&self.shared.warm, run.core.codex_thread_id.clone())
        else {
            return;
        };
        let (Some(process), Some(contract), Some(keepable)) =
            (run.process.take(), run.contract.take(), run.keepable.take())
        else {
            return;
        };
        let reread = run.core.next_id();
        let ask = json!({"jsonrpc": "2.0", "id": reread, "method": "config/read", "params": {"cwd": self.cwd, "includeLayers": false}});
        let mut bytes = ask.to_string().into_bytes();
        bytes.push(b'\n');
        process.unwritten.fetch_add(1, Ordering::SeqCst);
        let _ = process.stdin.send(bytes);
        let kept = Box::new(Kept {
            process,
            contract,
            native,
            config: keepable.config,
            cwd: self.cwd.clone(),
            next_id: reread + 1,
            usage_total: run.core.usage_total(),
            approval: keepable.approval,
            thread_path: keepable.thread_path,
        });
        warm.keep(
            (&self.shared.host.instance_id, &self.turn.thread_id),
            kept,
            reread,
        );
    }

    fn deadline(&self, run: &Attempt) -> Option<Instant> {
        let mut earliest = run.core.next_deadline();
        if let Some(at) = run.wait_until {
            earliest = Some(earliest.map_or(at, |known| known.min(at)));
        }
        let mut offer = |at: Instant| earliest = Some(earliest.map_or(at, |known| known.min(at)));
        if let StopPhase::Grace(at) = run.stop_phase {
            offer(at);
        }
        if let Some(at) = run.terminate_after
            && run
                .process
                .as_ref()
                .is_some_and(|process| process.terminate.is_none() && process.exit.is_none())
        {
            offer(at);
        }
        if let Some(terminate) = run
            .process
            .as_ref()
            .filter(|process| process.exit.is_none())
            .and_then(|process| process.terminate.as_ref())
        {
            offer(terminate.deadline);
        }
        earliest
    }

    async fn step(&mut self, run: &mut Attempt) {
        let deadline = self.deadline(run);
        let mut out = vec![0u8; 16 * 1024];
        let mut err = vec![0u8; 8 * 1024];
        let Some(process) = run.process.as_mut() else {
            return;
        };
        let timer = async {
            match deadline {
                Some(at) => sleep_until(at.into()).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            control = self.ctl.recv(), if self.ctl_open => {
                match control {
                    Some(control) => self.handle_control(run, control),
                    None => self.ctl_open = false,
                }
            }
            read = process.stdout.read(&mut out), if process.stdout_open => {
                match read {
                    Ok(n) if n > 0 => self.lines(run, &out[..n]),
                    _ => process.stdout_open = false,
                }
            }
            read = process.stderr.read(&mut err), if process.stderr_open => {
                match read {
                    Ok(n) if n > 0 => {
                        let chunk = String::from_utf8_lossy(&err[..n]).into_owned();
                        run.core.stderr = super::json::last_utf16(&format!("{}{chunk}", run.core.stderr), 8192);
                        run.core.stderr_since_output = super::json::last_utf16(&format!("{}{chunk}", run.core.stderr_since_output), 2048);
                    }
                    _ => process.stderr_open = false,
                }
            }
            () = process.written.notified() => {}
            exit = &mut process.exit_rx, if process.exit.is_none() => {
                process.exit = Some(exit.ok().flatten().unwrap_or(Exit { code: None, signal: None }));
                run.core.child_exited = true;
            }
            () = timer => run.core.tick(Instant::now()),
        }
        self.after_step(run);
    }

    /// Each line is handled, and the requests its events provoked are answered, before the next line is read.
    fn lines(&mut self, run: &mut Attempt, chunk: &[u8]) {
        let Some(process) = run.process.as_mut() else {
            return;
        };
        let mut complete = Vec::new();
        let mut parts = chunk.split(|byte| *byte == b'\n');
        process
            .line
            .extend_from_slice(parts.next().unwrap_or_default());
        for part in parts {
            complete.push(std::mem::replace(&mut process.line, part.to_vec()));
        }
        let oversized = process.line.len() > MAX_LINE;
        if oversized {
            process.line.clear();
        }
        for line in complete {
            run.core
                .on_line(&String::from_utf8_lossy(&line), Instant::now());
            self.drain(run);
            while self.ctl_open
                && let Ok(control) = self.ctl.try_recv()
            {
                self.handle_control(run, control);
                self.drain(run);
            }
        }
        if oversized {
            run.core.notice_error(fields_of(
                json!({"message": "codex sent a message longer than 64 MiB"}),
            ));
            run.core.settle(false, Some("protocol_error".into()));
        }
    }

    async fn call(
        &mut self,
        run: &mut Attempt,
        method: &str,
        params: Value,
    ) -> Result<Value, Failure> {
        run.core.flow = None;
        run.core
            .request(method, params, rpc_timeout(method), true, Instant::now());
        self.drain(run);
        loop {
            if let Some(result) = run.core.flow.take() {
                return result;
            }
            if run.relaunch.is_some() || run.core.settled {
                return Err(Failure::Settled);
            }
            self.step(run).await;
        }
    }

    async fn attempt(&mut self, number: u32) -> End {
        let mut env = self.shared.child_env();
        let launched_login = (self.route == Route::Own)
            .then(|| super::login::stamp(&env, &self.shared.host.home))
            .flatten();
        let kept = {
            let (shared, mut moved) = (self.shared.clone(), env);
            tokio::task::spawn_blocking(move || {
                home::keep_chats_out_of_history(
                    &mut moved,
                    &shared.host.home,
                    &shared.host.instance_id,
                    &shared.host.data_dir,
                    shared.host.team_cloud,
                    &home::MANAGED_CONFIGS.map(std::path::Path::new),
                );
                moved
            })
            .await
        };
        env = kept.expect("the home linking task ends");
        if let Some(tag) = &self.shared.host.engine_tag {
            env.set("OMB_ENGINE_TAG", tag.clone());
        }
        let base = env.clone();
        let mounted = mcp::mount(
            &mut env,
            &base,
            (&self.turn.harness_mcp, &self.turn.custom_mcp),
        );
        let mut app_server = vec!["app-server".to_owned()];
        app_server.extend(self.provider_args.clone());
        app_server.extend(args::tool_surface_args());
        app_server.extend(args::turn_config_args(
            self.turn.no_engine_images,
            skills::args(
                &self.turn.denied_skills,
                &self.shared.child_env(),
                &self.shared.host.home,
            ),
        ));
        app_server.extend(mounted.args.clone());
        if !mounted.private_env.is_empty() {
            app_server.extend(["-c".to_owned(), "features.shell_snapshot=false".to_owned()]);
        }
        let mut core = Core::new(
            self.route,
            self.command_cwd.clone(),
            &self.mode,
            self.shared.host.timing.steer_timeout,
            self.shared.host.notice_plan,
            Box::new(|| uuid::Uuid::new_v4().to_string()),
        );
        if self.route == Route::Own {
            core.login = Some(LoginWatch {
                mark: self.login_mark(),
                launched: launched_login,
                attempt: number,
                max_attempts: MAX_ATTEMPTS,
                race_retried: self.race_retried,
            });
        }
        let mut run = Attempt {
            number,
            core,
            process: None,
            stop_phase: StopPhase::Idle,
            terminate_after: None,
            relaunch: None,
            closed_handled: false,
            completed: false,
            compaction_handled: false,
            mounted,
            wait_until: None,
            reused: None,
            contract: None,
            keepable: None,
        };
        let taken = if let Some(warm) = self.shared.warm.clone() {
            let contract = self.contract(&app_server, &env, &run.mounted);
            run.contract = Some(contract.clone());
            let key = (
                self.shared.host.instance_id.as_str(),
                self.turn.thread_id.as_str(),
            );
            // Only the first launch may take a kept process over.
            if number == 0 && !self.announced {
                let native = self.turn.resume_cursor.clone();
                warm.take(key, contract, native).await
            } else {
                None
            }
        } else {
            None
        };
        match taken {
            Some(kept) => self.take_over(&mut run, *kept),
            None => match self.spawn(app_server, &env) {
                Ok(process) => run.process = Some(process),
                Err(error) => {
                    if !self.announced {
                        self.emit(fields_of(json!({"type": "turn.started"})));
                    }
                    run.core.spawn_failed(describe_spawn_failure(
                        &error,
                        &self.shared.config.cli,
                        &self.cwd,
                    ));
                    self.after_step(&mut run);
                    return End::Done;
                }
            },
        }
        if !self.announced {
            self.announced = true;
            self.emit(fields_of(json!({"type": "turn.started"})));
        }
        if let Err(failure) = self.handshake(&mut run).await
            && let Some(end) = self.failed(&mut run, failure).await
        {
            return end;
        }
        loop {
            if run.completed {
                return End::Done;
            }
            if let Some(relaunch) = run.relaunch.take() {
                return self.relaunch(&mut run, relaunch).await;
            }
            self.step(&mut run).await;
        }
    }

    fn contract(
        &self,
        argv: &[String],
        env: &crate::engine::claude_invocation::Entries<String>,
        mounted: &mcp::Mounted,
    ) -> Contract {
        let login = (self.route == Route::Own)
            .then(|| super::login::stamp(env, &self.shared.host.home))
            .flatten();
        Contract::new(
            &self.shared.config.cli,
            argv,
            env,
            &self.shared.host.home,
            &self.cwd,
            json!({"model": self.turn.model, "approvalMode": self.mode, "config": mounted.config}),
            login,
        )
    }

    fn take_over(&mut self, run: &mut Attempt, kept: Kept) {
        *self
            .pid
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = kept.process.pid;
        run.core.carry(kept.next_id, &kept.native, kept.usage_total);
        run.core.rollout = super::rollout::mark(&kept.thread_path);
        run.process = Some(kept.process);
        run.reused = Some(Carried {
            native: kept.native,
            config: kept.config,
            approval: kept.approval,
            thread_path: kept.thread_path,
        });
    }

    async fn handshake(&mut self, run: &mut Attempt) -> Result<(), Failure> {
        let carried = run.reused.take();
        let reused = carried.is_some();
        let mut initialized = Value::Null;
        if !reused {
            let version = self.shared.host.version.clone();
            initialized = self.call(run, "initialize", json!({"clientInfo": {"name": "openmausbot", "title": "OpenMausBot", "version": version}, "capabilities": {"experimentalApi": true}})).await?;
            run.core
                .write(json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}));
            self.drain(run);
        }
        let config = match self.call(run, "config/read", json!({"cwd": self.cwd, "includeLayers": false})).await {
            Ok(read) => read["config"].clone(),
            Err(Failure::Settled) => return Err(Failure::Settled),
            Err(Failure::Rpc { message, .. }) if message.to_lowercase().strip_prefix("invalid configuration").is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')) => {
                return Err(Failure::Plain("Codex rejected its configuration as invalid. Check ~/.codex/config.toml (or CODEX_HOME) for a broken entry, then retry.".into()));
            }
            Err(_) => return Err(Failure::Plain("Could not read Codex configuration; cannot safely update bot instructions. Retry after checking Codex.".into())),
        };
        // config/read reads the files again; the loaded thread keeps what it started with.
        if carried.as_ref().is_some_and(|kept| kept.config != config) {
            run.relaunch = Some(Relaunch::quiet());
            return Ok(());
        }
        let mut thread_config = Map::new();
        thread_config.extend(run.mounted.config.clone());
        if !run.mounted.private_env.is_empty() {
            if config["features"]["shell_snapshot"] == true {
                return Err(Failure::Plain(
                    "Codex could not disable inherited shell snapshots. No prompt was sent.".into(),
                ));
            }
            let policy = config.get("shell_environment_policy");
            if policy.is_some_and(|policy| !policy.is_object()) {
                return Err(Failure::Plain(
                    "Codex could not confirm its shell environment policy. No prompt was sent."
                        .into(),
                ));
            }
            thread_config.extend(
                mcp::extend_shell_exclusions(
                    policy.unwrap_or(&json!({})),
                    &run.mounted.private_env,
                )
                .map_err(Failure::Plain)?,
            );
        }
        let thread_config = if thread_config.is_empty() {
            json!({})
        } else {
            json!({"config": thread_config})
        };
        let split = self.turn.system_stable.is_some() && self.turn.system_volatile.is_some();
        let (system, volatile, roster) = if split {
            (
                self.turn.system_stable.clone().unwrap_or_default(),
                self.turn.system_volatile.clone().unwrap_or_default(),
                self.turn.system_roster.clone().unwrap_or_default(),
            )
        } else {
            (
                self.turn.system.clone().unwrap_or_default(),
                String::new(),
                String::new(),
            )
        };
        let note = |approval: &args::Approval| {
            instructions::sandbox_note(&approval.thread, &approval.turn)
        };
        let for_approval = |approval: &args::Approval| {
            instructions::developer_instructions(&config, &system, note(approval))
                .map_err(Failure::Plain)
        };
        for_approval(&self.approval)?;
        let selection = args::decode_selection(self.turn.model.as_deref());
        let recovery_text = self.turn.recovery_text.clone();
        let recovery = recovery_text.as_deref();
        let cursor = self
            .turn
            .resume_cursor
            .clone()
            .filter(|_| self.dropped.is_none());
        let cold = cursor.is_some()
            && self.turn.ephemeral
            && recovery.is_some_and(|text| !trim(text).is_empty());
        let (mut prompt_text, mut replayed) = if self.dropped.is_some() || cold {
            recovery::prompt(recovery, &self.turn.text)
        } else {
            (self.turn.text.clone(), false)
        };
        let mut busy = false;
        let mut approval = self.approval.clone();
        let mut started_model = Value::Null;
        let mut thread_path = Value::Null;
        if let Some(kept) = &carried {
            debug_assert_eq!(
                run.core.codex_thread_id.as_deref(),
                Some(kept.native.as_str())
            );
            approval = kept.approval.clone();
            thread_path = kept.thread_path.clone();
        } else if let Some(cursor) = cursor.as_ref().filter(|cursor| !cursor.is_empty() && !cold) {
            let mut params = json!({"threadId": cursor, "developerInstructions": for_approval(&approval)?, "model": selection.model});
            if let Some(provider) = &selection.provider {
                params["modelProvider"] = json!(provider);
            }
            merge(&mut params, &approval.thread);
            merge(&mut params, &thread_config);
            let mut resumed = self.call(run, "thread/resume", params.clone()).await;
            if let Err(Failure::Rpc { message, .. }) = &resumed
                && message.contains(cursor.as_str())
                && archived(message)
                && self
                    .call(run, "thread/unarchive", json!({"threadId": cursor}))
                    .await
                    .is_ok()
            {
                resumed = self.call(run, "thread/resume", params).await;
            }
            match resumed {
                Ok(resumed) => {
                    approval =
                        args::with_resolved_sandbox(approval, &resumed).map_err(Failure::Plain)?;
                    thread_path = resumed["thread"]["path"].clone();
                    run.core.resumed_native_thread = true;
                }
                Err(failure) => {
                    let rebuild = recovery::resume_rebuild(&failure, cursor, recovery, archived);
                    let Some(held) = rebuild
                        .filter(|_| !self.recovered && !self.stop_requested && !run.core.settled)
                    else {
                        return Err(failure);
                    };
                    self.recovered = true;
                    busy = held;
                    (prompt_text, replayed) = recovery::prompt(recovery, &self.turn.text);
                }
            }
        }
        if run.core.codex_thread_id.is_none() {
            let mut params = json!({"developerInstructions": for_approval(&approval)?, "cwd": self.cwd, "model": selection.model});
            if let Some(provider) = &selection.provider {
                params["modelProvider"] = json!(provider);
            }
            merge(&mut params, &approval.thread);
            params["ephemeral"] = json!(self.turn.ephemeral);
            merge(&mut params, &thread_config);
            let started = self.call(run, "thread/start", params).await?;
            approval = args::with_resolved_sandbox(approval, &started).map_err(Failure::Plain)?;
            run.core.codex_thread_id = json_id(&started["thread"]["id"]);
            started_model = started["model"].clone();
            thread_path = started["thread"]["path"].clone();
        }
        let Some(native) = run.core.codex_thread_id.clone() else {
            return Err(Failure::Plain(
                "Codex did not return a native thread id".into(),
            ));
        };
        let layout = self.turn.system_layout.as_ref().filter(|layout| {
            split
                && layout.iter().map(|(_, length, _)| length).sum::<usize>()
                    == super::text::utf16_len(&system)
        });
        let sync = instructions::sync(
            &self.shared.host.data_dir,
            &self.turn.thread_id,
            &native,
            instructions::Block {
                instructions: &for_approval(&approval)?,
                volatile: &volatile,
                roster: &roster,
                layout,
                resumed: run.core.resumed_native_thread,
                limit: instructions::limit(
                    self.login_mark()().is_some(),
                    selection.provider.as_deref(),
                ),
                can_reset: recovery.is_some_and(|text| !trim(text).is_empty()),
                mention: self.turn.mention_turn,
                config_updated: !reused,
            },
        )
        .map_err(Failure::Plain)?;
        if let Some(reason) = sync.reset {
            self.drop_session(run, reason);
            return Ok(());
        }
        if let Some(inject) = &sync.inject {
            match self.call(run, "thread/inject_items", inject.clone()).await {
                Ok(_) => {}
                Err(failure) => {
                    if matches!(failure, Failure::Rpc { .. }) {
                        sync.refused();
                    }
                    let message = failure.message();
                    if method_missing(&message) {
                        if recovery.is_some_and(|text| !trim(text).is_empty()) {
                            self.drop_session(run, "instruction-unsupported");
                            return Ok(());
                        }
                        return Err(Failure::Plain(format!(
                            "This Codex version cannot update bot instructions in a resumed session. Update Codex and retry: {message}"
                        )));
                    }
                    return Err(failure);
                }
            }
        }
        sync.accepted().map_err(Failure::Plain)?;
        if sync.deliver_volatile {
            prompt_text = instructions::with_note(
                &instructions::volatile_note(&volatile, sync.had_volatile),
                &prompt_text,
            );
        }
        if sync.deliver_roster {
            prompt_text = instructions::with_note(
                &instructions::roster_note(&roster, sync.had_roster),
                &prompt_text,
            );
        }
        let model = if !started_model.is_null() {
            started_model
        } else {
            self.turn
                .model
                .as_ref()
                .map_or(Value::Null, |model| json!(model))
        };
        let mut session = json!({"type": "session.started", "sessionId": native, "model": model});
        if let Some(selected) = self.turn.model.as_ref().filter(|model| !model.is_empty()) {
            session["selectedModel"] = json!(selected);
        }
        if replayed || busy {
            session["rebuilt"] = json!(true);
        }
        self.emit(fields_of(session));
        if busy || self.dropped == Some("instruction-unsupported") || (replayed && !cold) {
            self.emit(fields_of(
                json!({"type": "runtime.notice", "message": recovery::notice(busy, self.dropped)}),
            ));
        }
        let text = with_trailing_clock(&prompt_text);
        let mut input = if text.is_empty() {
            Vec::new()
        } else {
            vec![json!({"type": "text", "text": text})]
        };
        input.extend(
            super::images::inputs(&self.turn.images)
                .await
                .map_err(Failure::Plain)?,
        );
        // A kept process started its servers in an earlier turn.
        let waiting = if !reused && mcp::supports_startup(&initialized["userAgent"]) {
            mcp::enabled(&run.mounted.names, &config)
        } else {
            Vec::new()
        };
        run.wait_until = Some(Instant::now() + mcp::STARTUP_WAIT);
        while !run.core.startup.settled(&waiting)
            && !self.stop_requested
            && !run.core.settled
            && run.relaunch.is_none()
            && run.wait_until.is_some_and(|at| Instant::now() < at)
            && run
                .process
                .as_ref()
                .is_some_and(|process| process.exit.is_none())
        {
            self.step(run).await;
        }
        run.wait_until = None;
        let alive = run
            .process
            .as_ref()
            .is_some_and(|process| process.exit.is_none());
        if !alive || self.stop_requested || run.core.settled {
            return Ok(());
        }
        let mut params = json!({"threadId": native, "input": input});
        merge(&mut params, &approval.turn);
        if let Some(effort) = self
            .turn
            .effort
            .as_ref()
            .filter(|effort| !effort.is_empty())
        {
            params["effort"] = json!(effort);
        }
        if let Some(tier) = &selection.service_tier {
            params["serviceTierForTurn"] = json!(tier);
        }
        run.core.begin_native_turn();
        run.keepable = Some(Keepable {
            config: config.clone(),
            approval: approval.clone(),
            thread_path,
        });
        self.call(run, "turn/start", params).await?;
        if !run.core.compacted {
            sync.commit();
        }
        Ok(())
    }

    /// The conversation moves to a fresh session, built from the chat, on the next launch.
    fn drop_session(&mut self, run: &mut Attempt, reason: &'static str) {
        self.dropped = Some(reason);
        run.relaunch = Some(Relaunch {
            reason: reason.replace('-', "_"),
            message: "Codex did not shut down while moving this conversation to a fresh session"
                .into(),
            failed_stop: "rpc_error",
            quiet: false,
        });
    }

    async fn failed(&mut self, run: &mut Attempt, failure: Failure) -> Option<End> {
        if run.core.settled || run.core.abandoned || run.relaunch.is_some() {
            return None;
        }
        let raw = failure.message();
        let refused = self.route == Route::Own
            && (self.login_mark())().is_some()
            && errors::sign_in_refused(&json!({"message": raw}));
        let reported = if refused {
            errors::sign_in_expired(&raw)
        } else {
            errors::user_error(&raw, self.route, None, self.shared.host.notice_plan)
        };
        let needs_auth = refused || errors::needs_auth(&raw);
        let verdict = errors::classify(&raw, None);
        let invalid = errors::invalid_encrypted_content(&failure.as_error_value());
        // A kept process that fails before the turn was accepted is replaced, without a word.
        if run.core.reused
            && !invalid
            && !self.stop_requested
            && run.core.codex_turn_id.is_none()
            && run.core.early_empty()
        {
            return Some(self.relaunch(run, Relaunch::quiet()).await);
        }
        if !invalid
            && !self.stop_requested
            && !needs_auth
            && run.core.codex_turn_id.is_none()
            && run.core.early_empty()
            && verdict.transient
            && run.number < MAX_ATTEMPTS - 1
            && !run.core.saw_stream_delta()
            && !self.recovered
        {
            let relaunch = Relaunch {
                reason: verdict.reason.to_owned(),
                message: reported,
                failed_stop: "rpc_error",
                quiet: false,
            };
            return Some(self.relaunch(run, relaunch).await);
        }
        if invalid {
            let broken = run.core.broken_session(
                self.turn
                    .resume_cursor
                    .as_deref()
                    .filter(|cursor| !cursor.is_empty()),
            );
            run.core.note_invalid_encrypted(broken);
        }
        if !refused && self.route == Route::Own && errors::missing_credentials(&raw) {
            self.shared.logins.forget();
        }
        let mut fields = errors::action_failure(&reported, run.core.early_ran_tool());
        if needs_auth {
            fields.insert("setup".into(), json!(true));
        } else {
            errors::limit_facts(
                &raw,
                self.route,
                None,
                &mut fields,
                jiff::Timestamp::now().as_millisecond(),
            );
        }
        run.core.notice_error(fields);
        let reason = if needs_auth {
            "auth_required"
        } else if verdict.reason == "provider_safety" {
            "provider_safety"
        } else if run.core.state_invalid_encrypted() {
            "invalid_encrypted_content"
        } else {
            "rpc_error"
        };
        run.core.settle(false, Some(reason.to_owned()));
        self.after_step(run);
        None
    }

    async fn relaunch(&mut self, run: &mut Attempt, relaunch: Relaunch) -> End {
        let delay_ms = if relaunch.quiet {
            0
        } else {
            backoff_ms(run.number)
        };
        if !relaunch.quiet {
            self.emit(fields_of(json!({"type": "turn.retrying", "attempt": run.number + 1, "delayMs": delay_ms, "reason": relaunch.reason})));
        }
        run.core.abandon();
        self.start_terminate(run);
        let patience = Instant::now() + TERMINATE_GRACE + KILL_GRACE + RELAUNCH_EXIT_WAIT;
        while run
            .process
            .as_ref()
            .is_some_and(|process| process.exit.is_none() && !process.terminate_failed)
        {
            self.step(run).await;
        }
        while run
            .process
            .as_ref()
            .is_some_and(|process| process.exit.is_none())
            && Instant::now() < patience
        {
            self.step(run).await;
        }
        if run
            .process
            .as_ref()
            .is_some_and(|process| process.exit.is_none())
        {
            run.core
                .notice_error(fields_of(json!({"message": relaunch.message})));
            run.core
                .settle(false, Some(relaunch.failed_stop.to_owned()));
            self.after_step(run);
            return End::Done;
        }
        let wait = Duration::from_millis(
            ((delay_ms as f64 * self.shared.host.timing.retry_scale).round() as u64).max(1),
        );
        let wake = tokio::time::Instant::now() + wait;
        while !self.stop_requested {
            tokio::select! {
                () = tokio::time::sleep_until(wake) => break,
                Some(control) = self.ctl.recv() => match control {
                    Control::Interrupt(tx) => {
                        self.stop_requested = true;
                        self.waiters.push(tx);
                    }
                    Control::Steer(_, tx) => drop(tx.send(SteerOutcome::Refused)),
                    Control::Respond { tx, .. } => drop(tx.send(Respond::Unavailable)),
                },
            }
        }
        if self.stop_requested {
            run.core.settle(false, Some("interrupted".into()));
            self.after_step(run);
            return End::Done;
        }
        End::Retry(run.number + u32::from(!relaunch.quiet))
    }
}

pub(super) fn spawn_process(
    cli: &str,
    argv: Vec<String>,
    env: &crate::engine::claude_invocation::Entries<String>,
    cwd: &str,
) -> io::Result<Process> {
    let mut command = Command::new(cli);
    command
        .args(argv)
        .env_clear()
        .envs(env.iter())
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut probe = ProbeProcess::spawn(&mut command)?;
    let mut stdin = probe.take_stdin().expect("piped stdin");
    let stdout = probe.take_stdout().expect("piped stdout");
    let stderr = probe.take_stderr().expect("piped stderr");
    let pid = probe.id();
    let group = probe.id().and_then(|id| Pid::from_raw(id as i32));
    let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let unwritten = Arc::new(AtomicUsize::new(0));
    let written = Arc::new(Notify::new());
    let (pending, wake) = (unwritten.clone(), written.clone());
    tokio::spawn(async move {
        while let Some(bytes) = stdin_rx.recv().await {
            let sent = stdin.write_all(&bytes).await.is_ok();
            pending.fetch_sub(1, Ordering::SeqCst);
            wake.notify_one();
            if !sent {
                break;
            }
        }
        while stdin_rx.recv().await.is_some() {
            pending.fetch_sub(1, Ordering::SeqCst);
        }
    });
    let (exit_tx, exit_rx) = oneshot::channel();
    tokio::spawn(async move {
        let exit = probe.cleanup_on_exit().await.ok().map(|status| Exit {
            code: status.code,
            signal: status.signal,
        });
        let _ = exit_tx.send(exit);
        let _ = probe.finish().await;
    });
    Ok(Process {
        pid,
        stdin: stdin_tx,
        unwritten,
        written,
        stdout,
        stderr,
        exit_rx,
        group,
        stdout_open: true,
        stderr_open: true,
        exit: None,
        line: Vec::new(),
        terminate: None,
        terminate_failed: false,
    })
}

/// Node captures the process tree (a synchronous `ps` on macOS) between settling a turn and signalling its app-server,
/// so the app-server reads what settling wrote, the answers to what the turn left open, first.
fn lead_over(run: &mut Attempt, now: Instant) -> bool {
    !run.core.settled || now >= *run.terminate_after.get_or_insert(now + SETTLE_POLL)
}

fn merge(target: &mut Value, extra: &Value) {
    if let (Some(target), Some(extra)) = (target.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            target.insert(key.clone(), value.clone());
        }
    }
}

fn json_id(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

fn archived(message: &str) -> bool {
    message.match_indices("is archived").any(|(at, _)| {
        let before = message[..at].chars().next_back();
        let after = message[at + "is archived".len()..].chars().next();
        let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        !word(before) && !word(after)
    })
}

fn method_missing(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("method not found")
        || lower.contains("unknown method")
        || lower.contains("unknown variant `thread/inject_items`")
}
