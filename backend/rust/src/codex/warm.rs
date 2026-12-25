//! App-servers kept running between the turns of one conversation. Pinned Node: `server/drivers/codex-warm.ts`.
//! Security invariant: a kept process is filed under its instance and conversation, and serves a later turn only when
//! everything it was started with is unchanged and that turn resumes the native thread it holds. Its harness bearers
//! are stable per conversation and honoured only during that conversation's turn.
use super::args::Approval;
use super::core::Usage;
use super::run::{Exit, KILL_GRACE, Process, TERMINATE_GRACE};
use crate::engine::claude_invocation::Entries;
use rustix::process::{Signal, kill_process_group};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    sync::{Notify, oneshot},
};

const DEFAULT_IDLE_MS: u64 = 10 * 60_000;
const SMALL_BOX_IDLE_MS: u64 = 150_000;
const MINIMUM_IDLE_MS: u64 = 10_000;
/// Node's `setTimeout` reads a longer delay as one millisecond, so a longer setting is unusable there.
const MAX_TIMER_MS: u64 = 2_147_483_647;
const SMALL_BOX_BYTES: u64 = 5 << 29;

/// Everything an app-server is given when it starts and when its thread starts. Held in memory only: it carries
/// credentials and is never written or printed.
#[derive(Clone, PartialEq)]
pub(super) struct Contract {
    cli: (String, Option<(u64, u64, i64, i64)>),
    config_file: Option<Vec<u8>>,
    args: Vec<String>,
    env: Vec<(String, String)>,
    cwd: String,
    thread: Value,
    login: Option<String>,
    home: PathBuf,
}

impl Contract {
    pub fn new(
        cli: &str,
        args: &[String],
        env: &Entries<String>,
        fallback_home: &Path,
        cwd: &str,
        thread: Value,
        login: Option<String>,
    ) -> Self {
        let mut sorted: Vec<(String, String)> = env
            .iter()
            .map(|(key, value)| (key.to_owned(), value.clone()))
            .collect();
        sorted.sort();
        Self {
            cli: cli_identity(cli, env.get("PATH").map(String::as_str)),
            config_file: config_file(env, fallback_home),
            args: args.to_vec(),
            env: sorted,
            cwd: cwd.to_owned(),
            thread,
            login,
            home: fallback_home.to_path_buf(),
        }
    }

    pub(super) fn model(&self) -> Option<&str> {
        self.thread["model"].as_str()
    }

    /// Whether the CLI, its config file and the sign-in are still what this process was started with.
    pub(super) fn unchanged_outside(&self) -> bool {
        let env: Entries<String> = self.env.iter().cloned().collect();
        cli_identity(&self.cli.0, None) == self.cli
            && config_file(&env, &self.home) == self.config_file
            && (self.login.is_none() || super::login::stamp(&env, &self.home) == self.login)
    }
}

fn config_file(env: &Entries<String>, fallback_home: &Path) -> Option<Vec<u8>> {
    super::home::codex_home(env, fallback_home)
        .and_then(|home| std::fs::read(home.join("config.toml")).ok())
}

/// Which copy of the CLI a launch runs: an update in place replaces the file.
fn cli_identity(cli: &str, path: Option<&str>) -> (String, Option<(u64, u64, i64, i64)>) {
    let at = if cli.contains('/') {
        cli.to_owned()
    } else {
        path.unwrap_or_default()
            .split(':')
            .filter(|folder| !folder.is_empty())
            .map(|folder| format!("{folder}/{cli}"))
            .find(|candidate| Path::new(candidate).is_file())
            .unwrap_or_else(|| cli.to_owned())
    };
    let identity = std::fs::metadata(&at)
        .ok()
        .map(|meta| (meta.ino(), meta.len(), meta.mtime(), meta.mtime_nsec()));
    (at, identity)
}

/// A process kept after a completed turn, with what its next turn needs to carry on.
pub(super) struct Kept {
    pub process: Process,
    pub contract: Contract,
    /// The native thread it has loaded.
    pub native: String,
    /// The configuration it reported last: Codex adds plugins and their MCP servers some time after it starts.
    pub config: Value,
    pub cwd: String,
    pub next_id: i64,
    /// Codex counts a thread's tokens per process, so the next turn starts from this.
    pub usage_total: Option<Usage>,
    pub approval: Approval,
    pub thread_path: Value,
}

enum Wanted {
    Take {
        /// None takes whatever is kept, for the caller to check.
        matching: Option<Box<(Contract, Option<String>)>>,
        to: oneshot::Sender<Option<Box<Kept>>>,
    },
    Close(oneshot::Sender<()>),
}

struct Slot {
    /// Ascending, so the smallest is the one idle longest.
    id: u64,
    wanted: oneshot::Sender<Wanted>,
    /// The native thread and the model the process was started for.
    holds: (String, Option<String>),
    cwd: String,
}

/// One conversation's kept process, as a caller may ask about it.
pub struct Held {
    pub instance: String,
    pub native: String,
    pub model: Option<String>,
    pub cwd: String,
}

type Key = (String, String);

/// The kept app-servers of this server process.
pub struct Warm {
    slots: Mutex<HashMap<Key, Slot>>,
    next: AtomicU64,
    /// Keeper tasks still holding or ending a process.
    live: AtomicUsize,
    ended: Notify,
    keep: bool,
    idle: Duration,
    most: usize,
}

impl Warm {
    /// `OMB_CODEX_SESSION_KEEP=0` ends every app-server with its turn.
    pub fn from_env(setting: impl Fn(&str) -> Option<String>, box_bytes: u64) -> Self {
        Self {
            slots: Mutex::default(),
            next: AtomicU64::new(0),
            live: AtomicUsize::new(0),
            ended: Notify::new(),
            keep: setting("OMB_CODEX_SESSION_KEEP").as_deref() != Some("0"),
            idle: idle_time(&setting, box_bytes),
            most: idle_cap(&setting, box_bytes),
        }
    }

    fn slots(&self) -> MutexGuard<'_, HashMap<Key, Slot>> {
        self.slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether a completed turn may leave its process here.
    pub(super) fn accepts(&self, key: (&str, &str)) -> bool {
        self.keep
            && !self
                .slots()
                .contains_key(&(key.0.to_owned(), key.1.to_owned()))
    }

    pub(super) fn keep(self: &Arc<Self>, key: (&str, &str), kept: Box<Kept>, reread: i64) {
        let key = (key.0.to_owned(), key.1.to_owned());
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (wanted, asked) = oneshot::channel();
        let over = {
            let mut slots = self.slots();
            let holds = (
                kept.native.clone(),
                kept.contract.model().map(str::to_owned),
            );
            let cwd = kept.cwd.clone();
            let slot = Slot {
                id,
                wanted,
                holds,
                cwd,
            };
            slots.insert(key.clone(), slot);
            let oldest = (slots.len() > self.most.max(1))
                .then(|| {
                    slots
                        .iter()
                        .min_by_key(|(_, slot)| slot.id)
                        .map(|(key, _)| key.clone())
                })
                .flatten();
            oldest.and_then(|key| slots.remove(&key))
        };
        if let Some(slot) = over {
            let (done, _) = oneshot::channel();
            let _ = slot.wanted.send(Wanted::Close(done));
        }
        self.live.fetch_add(1, Ordering::SeqCst);
        let warm = self.clone();
        tokio::spawn(async move {
            keeper(&warm, (key, id), kept, asked, reread).await;
            if warm.live.fetch_sub(1, Ordering::SeqCst) == 1 {
                warm.ended.notify_waiters();
            }
        });
    }

    /// The conversation's kept process when it can serve this turn. Any other one is ended before this returns, so a
    /// new process never loads a native thread an old one still holds.
    pub(super) async fn take(
        &self,
        key: (&str, &str),
        contract: Contract,
        native: Option<String>,
    ) -> Option<Box<Kept>> {
        self.ask(key, Some(Box::new((contract, native)))).await
    }

    /// Takes the conversation's kept process out of the pool without matching it: the caller checks it, then keeps or
    /// ends it.
    pub(super) async fn lend(&self, key: (&str, &str)) -> Option<Box<Kept>> {
        self.ask(key, None).await
    }

    async fn ask(
        &self,
        key: (&str, &str),
        matching: Option<Box<(Contract, Option<String>)>>,
    ) -> Option<Box<Kept>> {
        let slot = self.slots().remove(&(key.0.to_owned(), key.1.to_owned()))?;
        let (to, answer) = oneshot::channel();
        slot.wanted.send(Wanted::Take { matching, to }).ok()?;
        answer.await.ok().flatten()
    }

    /// The kept processes of one conversation.
    pub fn held(&self, thread: &str) -> Vec<Held> {
        self.slots()
            .iter()
            .filter(|(key, _)| key.1 == thread)
            .map(|((instance, _), slot)| Held {
                cwd: slot.cwd.clone(),
                instance: instance.clone(),
                native: slot.holds.0.clone(),
                model: slot.holds.1.clone(),
            })
            .collect()
    }

    /// Ends the kept processes of these conversations, on every instance.
    pub async fn close_threads(&self, threads: &[String]) {
        let closing: Vec<Slot> = {
            let mut slots = self.slots();
            let keys: Vec<Key> = slots
                .keys()
                .filter(|(_, thread)| threads.contains(thread))
                .cloned()
                .collect();
            keys.iter().filter_map(|key| slots.remove(key)).collect()
        };
        close(closing).await;
    }

    /// Ends every kept process, and returns once none is left.
    pub async fn close_all(&self) {
        let closing: Vec<Slot> = self.slots().drain().map(|(_, slot)| slot).collect();
        close(closing).await;
        loop {
            let ended = self.ended.notified();
            tokio::pin!(ended);
            ended.as_mut().enable();
            if self.live.load(Ordering::SeqCst) == 0 {
                return;
            }
            ended.await;
        }
    }
}

async fn close(slots: Vec<Slot>) {
    let waiting: Vec<_> = slots
        .into_iter()
        .filter_map(|slot| {
            let (done, over) = oneshot::channel();
            slot.wanted.send(Wanted::Close(done)).ok().map(|()| over)
        })
        .collect();
    for over in waiting {
        let _ = over.await;
    }
}

/// What a message no turn answers for comes to: a request is refused, the token total and the configuration asked for
/// after the last turn are kept.
pub(super) fn absorb(kept: &mut Kept, line: &[u8], reread: i64) -> Option<Value> {
    let message = crate::json_input::from_str::<Value>(&String::from_utf8_lossy(line)).ok()?;
    let id = message.get("id");
    if message["method"].is_string() {
        if let Some(id) = id {
            return Some(
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "No OpenMausBot turn is running on this thread."}}),
            );
        }
        let total = &message["params"]["tokenUsage"]["total"];
        if message["method"] == "thread/tokenUsage/updated"
            && message["params"]["threadId"] == kept.native.as_str()
            && total.is_object()
        {
            kept.usage_total = Some(Usage::total(total));
        }
    } else if id.and_then(Value::as_i64) == Some(reread)
        && let Some(config) = message["result"].get("config")
    {
        kept.config = config.clone();
    }
    None
}

pub(super) fn send(process: &Process, message: &Value) {
    let mut bytes = message.to_string().into_bytes();
    bytes.push(b'\n');
    process.unwritten.fetch_add(1, Ordering::SeqCst);
    let _ = process.stdin.send(bytes);
}

fn alive(process: &mut Process) -> bool {
    if process.exit.is_none()
        && let Ok(exit) = process.exit_rx.try_recv()
    {
        process.exit = Some(exit.unwrap_or(Exit {
            code: None,
            signal: None,
        }));
    }
    process.exit.is_none() && process.stdout_open
}

async fn keeper(
    warm: &Warm,
    (key, id): (Key, u64),
    mut kept: Box<Kept>,
    mut asked: oneshot::Receiver<Wanted>,
    reread: i64,
) {
    let idle = tokio::time::sleep(warm.idle);
    tokio::pin!(idle);
    let mut out = vec![0u8; 16 * 1024];
    let mut err = vec![0u8; 8 * 1024];
    let wanted = loop {
        let process = &mut kept.process;
        tokio::select! {
            biased;
            wanted = &mut asked => break wanted.ok(),
            () = &mut idle => break None,
            exit = &mut process.exit_rx, if process.exit.is_none() => {
                process.exit = Some(exit.ok().flatten().unwrap_or(Exit { code: None, signal: None }));
                break None;
            }
            read = process.stderr.read(&mut err), if process.stderr_open => {
                if !matches!(read, Ok(n) if n > 0) {
                    process.stderr_open = false;
                }
            }
            read = process.stdout.read(&mut out), if process.stdout_open => {
                let Ok(n @ 1..) = read else {
                    process.stdout_open = false;
                    break None;
                };
                for byte in &out[..n] {
                    if *byte != b'\n' {
                        kept.process.line.push(*byte);
                        continue;
                    }
                    let line = std::mem::take(&mut kept.process.line);
                    if let Some(reply) = absorb(&mut kept, &line, reread) {
                        send(&kept.process, &reply);
                    }
                }
                if kept.process.line.len() > super::run::MAX_LINE {
                    break None;
                }
            }
        }
    };
    {
        let mut slots = warm.slots();
        if slots.get(&key).is_some_and(|slot| slot.id == id) {
            slots.remove(&key);
        }
    }
    match wanted {
        Some(Wanted::Take { matching, to }) => {
            let matches = matching.is_none_or(|matching| {
                let (contract, native) = *matching;
                kept.contract == contract && native.as_deref() == Some(kept.native.as_str())
            });
            if alive(&mut kept.process) && matches {
                if let Err(Some(refused)) = to.send(Some(kept)) {
                    end(refused.process).await;
                }
            } else {
                end(kept.process).await;
                let _ = to.send(None);
            }
        }
        Some(Wanted::Close(done)) => {
            end(kept.process).await;
            let _ = done.send(());
        }
        None => end(kept.process).await,
    }
}

/// Ends the whole group: an app-server's MCP servers and shells can outlive it.
pub(super) async fn end(mut process: Process) {
    if process.exit.is_some() {
        return;
    }
    // Anything queued for it (a refusal, an answer) is written before it is signalled.
    while process.unwritten.load(Ordering::SeqCst) > 0 {
        let written = process.written.clone();
        if tokio::time::timeout(Duration::from_millis(200), written.notified())
            .await
            .is_err()
        {
            break;
        }
    }
    for (signal, grace) in [(Signal::TERM, TERMINATE_GRACE), (Signal::KILL, KILL_GRACE)] {
        if let Some(group) = process.group {
            let _ = kill_process_group(group, signal);
        }
        if tokio::time::timeout(grace, &mut process.exit_rx)
            .await
            .is_ok()
        {
            return;
        }
    }
}

fn usable(raw: Option<String>) -> Option<u64> {
    raw?.trim()
        .parse::<f64>()
        .ok()
        .filter(|value| *value > 0.0 && *value <= MAX_TIMER_MS as f64)
        .map(|value| value as u64)
}

fn idle_time(setting: &impl Fn(&str) -> Option<String>, box_bytes: u64) -> Duration {
    let either =
        |own: &str, shared: &str| usable(setting(own).or_else(|| setting(shared))).unwrap_or(0);
    let minimum = MINIMUM_IDLE_MS.max(either(
        "OMB_CODEX_SESSION_IDLE_MIN_MS",
        "OMB_SESSION_IDLE_MIN_MS",
    ));
    let configured = match either("OMB_CODEX_SESSION_IDLE_MS", "OMB_SESSION_IDLE_MS") {
        0 if box_bytes <= SMALL_BOX_BYTES => SMALL_BOX_IDLE_MS,
        0 => DEFAULT_IDLE_MS,
        set => set,
    };
    Duration::from_millis(configured.max(minimum))
}

/// No more app-servers stay idle at once than this, whatever the idle time allows.
fn idle_cap(setting: &impl Fn(&str) -> Option<String>, box_bytes: u64) -> usize {
    if let Some(set) = setting("OMB_IDLE_ENGINES_MAX")
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|set| *set >= 1)
    {
        return set;
    }
    if box_bytes <= SMALL_BOX_BYTES {
        return 1;
    }
    usize::try_from(box_bytes / (2 << 30))
        .unwrap_or(8)
        .clamp(4, 8)
}

/// The machine's memory; unreadable counts as a small box, which keeps less.
pub fn box_bytes() -> u64 {
    #[cfg(target_os = "linux")]
    {
        let info = rustix::system::sysinfo();
        #[allow(clippy::unnecessary_cast)]
        let total = (info.totalram as u64).saturating_mul(u64::from(info.mem_unit));
        total
    }
    #[cfg(not(target_os = "linux"))]
    {
        std::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", "hw.memsize"])
            .output()
            .ok()
            .and_then(|out| String::from_utf8(out.stdout).ok())
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(0)
    }
}

#[cfg(test)]
#[path = "warm_tests.rs"]
mod tests;
