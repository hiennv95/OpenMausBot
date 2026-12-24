//! Each bot's open database, Data sheet and running cards, shared by the bot's tools and the person's Data tab.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::engine::{self, BotDb, Interrupted, Watch};
use super::load::LoadScope;
use super::sheet::SHEET_FILE;
use super::sheet::{Broadcast, Sheet};
use super::{DATA_DB_FILE, DATA_TMP_DIR, DataError, limits};

/// A bot folder's DuckDB instance settings.
type Settings = Box<dyn Fn(&Path) -> Vec<(String, String)> + Send + Sync>;
/// The folders a bot's statements and loads may read files in; `None` refuses `data_load` and every file.
type Scopes = Box<dyn Fn(&str) -> Option<LoadScope> + Send + Sync>;
/// The folders a bot's exports may write into.
type ExportRoots = Box<dyn Fn(&str) -> Vec<PathBuf> + Send + Sync>;

/// A database no statement used for this long is closed, so its files are at rest.
pub const IDLE_CLOSE: Duration = Duration::from_secs(10 * 60);
/// DuckDB's share of a small box: three instances at their small-box limit beside a warm engine and a browser.
const SMALL_BOX_DUCKDB_SHARE: f64 = 1.0 / 3.0;

pub struct DataService {
    data_dir: PathBuf,
    settings: Settings,
    scopes: Option<Scopes>,
    exports: Option<ExportRoots>,
    broadcast: Option<Broadcast>,
    budget: Arc<Budget>,
    bots: Mutex<HashMap<String, Arc<Bot>>>,
}

pub(super) fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl DataService {
    pub fn new(
        data_dir: PathBuf,
        env: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        let cpus = std::thread::available_parallelism().map_or(1, usize::from);
        let memory = std::sync::OnceLock::new();
        let root = data_dir.clone();
        let env = Arc::new(env);
        let memory = Arc::new(memory);
        let slots = {
            let (env, memory) = (env.clone(), memory.clone());
            move || {
                let bytes = *memory.get_or_init(engine::box_memory_bytes);
                instance_slots(
                    bytes,
                    env("OMB_DUCKDB_MEMORY_LIMIT").is_some_and(|v| !v.is_empty()),
                )
            }
        };
        Self {
            data_dir,
            settings: Box::new(move |folder| {
                let bytes = *memory.get_or_init(engine::box_memory_bytes);
                engine::instance_settings(folder, &root, &*env, cpus, bytes)
            }),
            scopes: None,
            exports: None,
            broadcast: None,
            budget: Arc::new(Budget::new(
                Box::new(slots),
                Duration::from_millis(limits::SQL_TIMEOUT_MS),
            )),
            bots: Mutex::default(),
        }
    }

    /// `roots` gets the folders a bot's exports may write into: on Node the person's Downloads, the bot's working folder
    /// and its workspace.
    pub fn with_export_roots(
        mut self,
        roots: impl Fn(&str) -> Vec<PathBuf> + Send + Sync + 'static,
    ) -> Self {
        self.exports = Some(Box::new(roots));
        self
    }

    /// How many bot databases may be open at once, and how long an opening waits for one to fall idle.
    pub fn with_instance_slots(mut self, slots: usize, wait: Duration) -> Self {
        self.budget = Arc::new(Budget::new(Box::new(move || slots), wait));
        self
    }

    pub(super) fn export_roots(&self, bot_id: &str) -> Vec<PathBuf> {
        self.exports
            .as_ref()
            .map(|roots| roots(bot_id))
            .unwrap_or_default()
    }

    /// `deleteBot` and the sheet registry's `delete`: ends the bot's runs, closes its database and removes the database,
    /// its write-ahead log, its temporary folder and its sheet.
    pub fn delete_bot(&self, bot_id: &str) -> std::io::Result<()> {
        let bot = held(&self.bots).remove(bot_id);
        let folder = match &bot {
            Some(bot) => {
                for run in held(&bot.runs).values() {
                    run.call.cancel();
                }
                bot.shut(true);
                *held(&bot.sheet) = None;
                bot.folder.clone()
            }
            None => engine::folder_for(&self.data_dir, bot_id),
        };
        for name in [
            DATA_DB_FILE.to_owned(),
            format!("{DATA_DB_FILE}.wal"),
            SHEET_FILE.to_owned(),
        ] {
            match std::fs::remove_file(folder.join(name)) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        match std::fs::remove_dir_all(folder.join(DATA_TMP_DIR)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// `release`: every open database closed with its write-ahead log written into the file, to open again on its next
    /// statement. A statement still running is interrupted first.
    pub fn release(&self) {
        let bots: Vec<Arc<Bot>> = held(&self.bots).values().cloned().collect();
        for bot in bots {
            bot.shut(true);
        }
    }

    /// Closes each database no statement has used for `idle_for`; answers the bots whose database it closed.
    pub fn close_idle(&self, idle_for: Duration) -> Vec<String> {
        let bots: Vec<Arc<Bot>> = held(&self.bots).values().cloned().collect();
        bots.into_iter()
            .filter(|bot| {
                bot.idle_since()
                    .is_some_and(|since| since.elapsed() >= idle_for)
                    && bot.shut(false)
            })
            .map(|bot| bot.id.clone())
            .collect()
    }

    /// Checks every minute for databases idle for [`IDLE_CLOSE`] and closes them.
    pub fn spawn_idle_closer(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let service = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let Some(service) = service.upgrade() else {
                    return;
                };
                let _ = tokio::task::spawn_blocking(move || service.close_idle(IDLE_CLOSE)).await;
            }
        })
    }

    pub fn with_load_scope(
        mut self,
        scopes: impl Fn(&str) -> Option<LoadScope> + Send + Sync + 'static,
    ) -> Self {
        self.scopes = Some(Box::new(scopes));
        self
    }

    /// `broadcast` gets `{ kind: "data", botId, sheet }` each time a bot's sheet changes.
    pub fn with_broadcast(mut self, broadcast: impl Fn(Value) + Send + Sync + 'static) -> Self {
        self.broadcast = Some(Arc::new(broadcast));
        self
    }

    pub(super) fn scope(&self, bot_id: &str) -> Option<LoadScope> {
        self.scopes.as_ref().and_then(|scopes| scopes(bot_id))
    }

    pub(super) fn bot(&self, bot_id: &str) -> Arc<Bot> {
        held(&self.bots)
            .entry(bot_id.to_owned())
            .or_insert_with(|| {
                let folder = engine::folder_for(&self.data_dir, bot_id);
                Arc::new_cyclic(|this| Bot {
                    id: bot_id.to_owned(),
                    settings: (self.settings)(&folder),
                    folder,
                    broadcast: self.broadcast.clone(),
                    budget: self.budget.clone(),
                    this: this.clone(),
                    in_flight: AtomicUsize::new(0),
                    last_used: Mutex::new(Instant::now()),
                    open: RwLock::default(),
                    sheet: Mutex::default(),
                    runs: Mutex::default(),
                })
            })
            .clone()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lane {
    Bot,
    Panel,
}

struct Open {
    roots: Vec<PathBuf>,
    bot: Mutex<BotDb>,
    panel: Mutex<BotDb>,
    interrupts: [Arc<duckdb::InterruptHandle>; 2],
}

/// `instanceSlots`: unbounded on a normal machine or where `OMB_DUCKDB_MEMORY_LIMIT` sizes instances by hand; on a small
/// box as many as DuckDB's share holds at the small-box limit, at least one.
fn instance_slots(box_bytes: f64, sized_by_hand: bool) -> usize {
    if box_bytes > engine::SMALL_BOX_BYTES || sized_by_hand {
        return usize::MAX;
    }
    let instance = engine::SMALL_BOX_DUCKDB_MIB as f64 * 1024.0 * 1024.0;
    ((box_bytes * SMALL_BOX_DUCKDB_SHARE / instance).floor() as usize).max(1)
}

/// `InstanceBudget`: admits one opening at a time. A full budget closes the least recently used idle database; with none
/// idle it waits for one to finish its statement, and refuses only when none has by the deadline.
pub(super) struct Budget {
    slots: OnceLock<usize>,
    count: Box<dyn Fn() -> usize + Send + Sync>,
    wait: Duration,
    admitting: Mutex<()>,
    held: Mutex<Vec<Weak<Bot>>>,
}

impl Budget {
    fn new(count: Box<dyn Fn() -> usize + Send + Sync>, wait: Duration) -> Self {
        Self {
            slots: OnceLock::new(),
            count,
            wait,
            admitting: Mutex::default(),
            held: Mutex::default(),
        }
    }

    fn holds(&self, bot: &Bot) -> bool {
        held(&self.held)
            .iter()
            .any(|other| std::ptr::eq(other.as_ptr(), bot))
    }

    fn release(&self, bot: &Bot) {
        held(&self.held)
            .retain(|other| other.strong_count() > 0 && !std::ptr::eq(other.as_ptr(), bot));
    }

    fn admit(&self, bot: &Bot) -> Result<(), DataError> {
        let slots = *self.slots.get_or_init(|| (self.count)());
        let _turn = held(&self.admitting);
        let deadline = Instant::now() + self.wait;
        let mut wont_close: Vec<*const Bot> = Vec::new();
        loop {
            {
                let mut list = held(&self.held);
                list.retain(|other| other.strong_count() > 0);
                if list.iter().any(|other| std::ptr::eq(other.as_ptr(), bot)) {
                    return Ok(());
                }
                if list.len() < slots {
                    list.push(bot.this.clone());
                    return Ok(());
                }
            }
            let idle = held(&self.held)
                .iter()
                .filter_map(Weak::upgrade)
                .filter(|other| {
                    !std::ptr::eq(Arc::as_ptr(other), bot)
                        && !wont_close.contains(&Arc::as_ptr(other))
                })
                .filter_map(|other| other.idle_since().map(|since| (since, other)))
                .min_by_key(|(since, _)| *since);
            if let Some((_, other)) = idle {
                if !other.shut(false) {
                    wont_close.push(Arc::as_ptr(&other));
                }
                continue;
            }
            if Instant::now() >= deadline {
                let plural = if slots == 1 { "" } else { "s" };
                return Err(DataError::new(
                    "engine_unavailable",
                    &format!("This computer has memory for {slots} open bot database{plural}, and each one is still running a query."),
                )
                .with_hint("Try again in a minute, once one of those queries finishes.")
                .with_retryable());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

pub(super) struct Run {
    pub call: Arc<Call>,
    /// The card as it was before the first of the runs that replaced one another.
    pub previous: Option<Value>,
}

pub(super) struct Bot {
    pub id: String,
    folder: PathBuf,
    settings: Vec<(String, String)>,
    broadcast: Option<Broadcast>,
    budget: Arc<Budget>,
    this: Weak<Bot>,
    in_flight: AtomicUsize,
    last_used: Mutex<Instant>,
    open: RwLock<Option<Open>>,
    sheet: Mutex<Option<Sheet>>,
    pub runs: Mutex<HashMap<String, Run>>,
}

impl Bot {
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    fn reopen(&self, open: &mut Option<Open>, roots: &[PathBuf]) -> Result<(), DataError> {
        // DuckDB opens a file once per process, so both old connections go first.
        *open = None;
        if !self.budget.holds(self) {
            self.budget.admit(self)?;
        }
        let opened = BotDb::open(&self.folder, &self.settings, roots).and_then(|bot| {
            let panel = bot.second()?;
            Ok(Open {
                roots: roots.to_vec(),
                interrupts: [bot.interrupt_handle(), panel.interrupt_handle()],
                panel: Mutex::new(panel),
                bot: Mutex::new(bot),
            })
        });
        match opened {
            Ok(opened) => {
                *open = Some(opened);
                Ok(())
            }
            Err(error) => {
                self.budget.release(self);
                Err(error)
            }
        }
    }

    /// When the open database last finished a statement, if it is open and runs none.
    fn idle_since(&self) -> Option<Instant> {
        if self.in_flight.load(Ordering::SeqCst) > 0 {
            return None;
        }
        let open = self.open.try_read().ok()?;
        open.as_ref()?;
        Some(*held(&self.last_used))
    }

    /// Closes the database, its write-ahead log written into the file. Unless `interrupt`, only a database that runs
    /// nothing is closed; answers whether it is closed now.
    fn shut(&self, interrupt: bool) -> bool {
        if interrupt
            && let Some(open) = self
                .open
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
        {
            for handle in &open.interrupts {
                handle.interrupt();
            }
        }
        let open = if interrupt {
            Some(self.open.write().unwrap_or_else(PoisonError::into_inner))
        } else {
            self.open.try_write().ok()
        };
        let Some(mut open) = open else { return false };
        if !interrupt && self.in_flight.load(Ordering::SeqCst) > 0 {
            return false;
        }
        *open = None;
        self.budget.release(self);
        true
    }

    /// Opens the database unless it is open, whatever folders it was opened with.
    pub fn ensure_open(&self, roots: &[PathBuf]) -> Result<(), DataError> {
        let is_open = |open: &Option<Open>| open.is_some();
        if is_open(&self.open.read().unwrap_or_else(PoisonError::into_inner)) {
            return Ok(());
        }
        let mut open = self.open.write().unwrap_or_else(PoisonError::into_inner);
        if is_open(&open) {
            return Ok(());
        }
        self.reopen(&mut open, roots)
    }

    /// Runs `work` alone on one of the bot's two connections, on a database that reads files only inside `roots`. A
    /// database opened with other folders is reopened once nothing runs on it; its temporary tables end then.
    pub fn with_db<T>(
        &self,
        lane: Lane,
        roots: &[PathBuf],
        call: &Call,
        work: impl FnOnce(&BotDb) -> Result<T, DataError>,
    ) -> Result<T, DataError> {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        *held(&self.last_used) = Instant::now();
        let result = self.with_db_now(lane, roots, call, work);
        *held(&self.last_used) = Instant::now();
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        result
    }

    fn with_db_now<T>(
        &self,
        lane: Lane,
        roots: &[PathBuf],
        call: &Call,
        work: impl FnOnce(&BotDb) -> Result<T, DataError>,
    ) -> Result<T, DataError> {
        loop {
            {
                let open = self.open.read().unwrap_or_else(PoisonError::into_inner);
                if let Some(open) = open.as_ref().filter(|open| open.roots == roots) {
                    let database = held(match lane {
                        Lane::Bot => &open.bot,
                        Lane::Panel => &open.panel,
                    });
                    call.check()?;
                    call.watch.begin();
                    call.running.set(Some(database.interrupt_handle()));
                    let result = work(&database);
                    call.running.set(None);
                    return result;
                }
            }
            let mut open = self.open.write().unwrap_or_else(PoisonError::into_inner);
            if open.as_ref().is_none_or(|open| open.roots != roots) {
                self.reopen(&mut open, roots)?;
            }
        }
    }

    pub fn with_sheet<T>(&self, work: impl FnOnce(&mut Sheet) -> T) -> T {
        work(held(&self.sheet).get_or_insert_with(|| {
            Sheet::load(&self.folder, &self.id).with_broadcast(self.broadcast.clone())
        }))
    }

    /// Drops a result table nobody shows any more; one that stays costs only disk.
    pub fn forget_result(&self, roots: &[PathBuf], name: &str) {
        let call = Call::default();
        let _ = self.with_db(Lane::Panel, roots, &call, |database| {
            database.drop_result(name, &call.watch)
        });
    }
}

/// The connection a call is running on, once it has its turn: a call that still waits interrupts nobody.
#[derive(Default)]
struct Running(Mutex<Option<Arc<duckdb::InterruptHandle>>>);

impl Running {
    fn set(&self, handle: Option<Arc<duckdb::InterruptHandle>>) {
        *held(&self.0) = handle;
    }

    fn interrupt(&self) {
        if let Some(handle) = &*held(&self.0) {
            handle.interrupt();
        }
    }
}

/// One tool call or request: what stopped it, and the statement it is running.
#[derive(Default)]
pub(super) struct Call {
    pub watch: Watch,
    running: Running,
}

impl Call {
    pub fn cancel(&self) {
        self.watch.stop(Interrupted::Cancelled);
        self.running.interrupt();
    }

    pub fn check(&self) -> Result<(), DataError> {
        match self.watch.cause() {
            None => Ok(()),
            Some(_) => Err(DataError::new("cancelled", "The statement was cancelled.")),
        }
    }
}

/// The request went away (the engine's proxy or the browser closed it): its statement is cancelled, as Node aborts it.
struct CancelOnDrop {
    call: Arc<Call>,
    done: Arc<AtomicBool>,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if !self.done.load(Ordering::SeqCst) {
            self.call.cancel();
        }
    }
}

/// Runs `job` off the async threads and interrupts DuckDB on a timeout, when `is_active` turns false or when the returned
/// future is dropped.
pub(super) fn supervised<T: Send + 'static>(
    is_active: Arc<dyn Fn() -> bool + Send + Sync>,
    job: impl FnOnce(&Arc<Call>) -> T + Send + 'static,
) -> impl Future<Output = Result<T, String>> + Send {
    let call = Arc::<Call>::default();
    let done = Arc::<AtomicBool>::default();
    let guard = CancelOnDrop {
        call: call.clone(),
        done: done.clone(),
    };
    async move {
        let work = {
            let (call, done) = (call.clone(), done.clone());
            tokio::task::spawn_blocking(move || {
                let result = job(&call);
                done.store(true, Ordering::SeqCst);
                result
            })
        };
        let watcher = async {
            while !done.load(Ordering::SeqCst) && !work.is_finished() {
                tokio::time::sleep(Duration::from_millis(10)).await;
                let runs = held(&call.running.0).is_some();
                if !is_active() {
                    call.watch.stop(Interrupted::Cancelled);
                } else if runs && call.watch.running_ms() >= limits::SQL_TIMEOUT_MS {
                    call.watch.stop(Interrupted::Timeout);
                }
                if call.watch.cause().is_some() {
                    // DuckDB honours an interrupt only once its statement is dispatched, so it is delivered again until it settles.
                    call.running.interrupt();
                }
            }
        };
        watcher.await;
        drop(guard);
        work.await.map_err(|error| error.to_string())
    }
}
