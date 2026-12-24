//! Each bot's open database, Data sheet and running cards, shared by the bot's tools and the person's Data tab.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::Duration;

use serde_json::Value;

use super::engine::{self, BotDb, Interrupted, Watch};
use super::load::LoadScope;
use super::sheet::{Broadcast, Sheet};
use super::{DataError, limits};

/// A bot folder's DuckDB instance settings.
type Settings = Box<dyn Fn(&Path) -> Vec<(String, String)> + Send + Sync>;
/// The folders a bot's statements and loads may read files in; `None` refuses `data_load` and every file.
type Scopes = Box<dyn Fn(&str) -> Option<LoadScope> + Send + Sync>;

pub struct DataService {
    data_dir: PathBuf,
    settings: Settings,
    scopes: Option<Scopes>,
    broadcast: Option<Broadcast>,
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
        Self {
            data_dir,
            settings: Box::new(move |folder| {
                let bytes = *memory.get_or_init(engine::box_memory_bytes);
                engine::instance_settings(folder, &root, &env, cpus, bytes)
            }),
            scopes: None,
            broadcast: None,
            bots: Mutex::default(),
        }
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
                Arc::new(Bot {
                    id: bot_id.to_owned(),
                    settings: (self.settings)(&folder),
                    folder,
                    broadcast: self.broadcast.clone(),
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
    open: RwLock<Option<Open>>,
    sheet: Mutex<Option<Sheet>>,
    pub runs: Mutex<HashMap<String, Run>>,
}

impl Bot {
    fn reopen(&self, open: &mut Option<Open>, roots: &[PathBuf]) -> Result<(), DataError> {
        // DuckDB opens a file once per process, so both old connections go first.
        *open = None;
        let bot = BotDb::open(&self.folder, &self.settings, roots)?;
        *open = Some(Open {
            roots: roots.to_vec(),
            panel: Mutex::new(bot.second()?),
            bot: Mutex::new(bot),
        });
        Ok(())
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
