//! A Skill Burger run's memory between turns (`skill-burger/run-state.ts` and `history.ts` of pinned Node): each paused run
//! in its own file, written whole or not at all, so a process killed at any moment (`kill -9` included) leaves either the
//! last pause or the one before, and a ledger of each burger's recent runs.
//!
//! Security invariant: a pause is resumed once (its file is moved aside before the run goes on), only by the bot that
//! started it, and only within a day (a week for a run stopped at a failed step).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

pub const RUN_STATE_TTL_MS: i64 = 24 * 60 * 60_000;
pub const FAILED_RUN_TTL_MS: i64 = 7 * RUN_STATE_TTL_MS;
pub const RUNS_KEPT: usize = 12;
const NAMES_KEPT: usize = 200;

fn ttl(state: Option<&Value>) -> i64 {
    if state.and_then(|state| state["waiting"]["type"].as_str()) == Some("failed") {
        FAILED_RUN_TTL_MS
    } else {
        RUN_STATE_TTL_MS
    }
}

fn read(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn modified_ms(path: &Path) -> Option<i64> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    Some(
        modified
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis() as i64,
    )
}

/// `writeFileAtomic(path, text, { mode: 0o600 })` in a private folder.
fn write(dir: &Path, path: &Path, text: &str) -> std::io::Result<()> {
    crate::skills::files::make_private_dir(dir)?;
    crate::memory::store::write_atomic(path, text)
}

pub struct RunStates {
    dir: PathBuf,
    now: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl RunStates {
    pub fn new(dir: PathBuf, now: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        Self {
            dir,
            now: Box::new(now),
        }
    }

    fn file(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// Drops what is too old to resume.
    fn sweep(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == "history.json" {
                continue;
            }
            let path = entry.path();
            let Some(mtime) = modified_ms(&path) else {
                return;
            };
            let age = (self.now)() - mtime;
            if age > RUN_STATE_TTL_MS && age > ttl(read(&path).as_ref()) {
                let _ = fs::remove_file(&path);
            }
        }
    }

    pub fn save(&self, state: &Value) -> std::io::Result<()> {
        let id = state["id"].as_str().unwrap_or_default();
        write(&self.dir, &self.file(id), &state.to_string())?;
        self.sweep();
        Ok(())
    }

    /// The newest run in `thread_id` paused on the teammates' replies to `handoffs`.
    pub fn waiting_in(&self, thread_id: &str, handoffs: &[String]) -> Option<Value> {
        let mut newest: Option<Value> = None;
        for entry in fs::read_dir(&self.dir).ok()?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".json") || name == "history.json" {
                continue;
            }
            let Some(seen) = read(&entry.path()) else {
                continue;
            };
            let ours = seen["delegation"]["requests"]
                .as_array()
                .is_some_and(|requests| {
                    requests.iter().any(|request| {
                        handoffs
                            .iter()
                            .any(|id| request["requestId"] == id.as_str())
                    })
                });
            let created = seen["createdAt"].as_i64().unwrap_or_default();
            let newer = newest
                .as_ref()
                .is_none_or(|known| created > known["createdAt"].as_i64().unwrap_or_default());
            if seen["threadId"] == thread_id
                && seen["waiting"]["type"] == "teammates"
                && ours
                && (self.now)() - created <= RUN_STATE_TTL_MS
                && newer
            {
                newest = Some(seen);
            }
        }
        newest
    }

    /// The paused run, taken so nobody else can resume it; None when it is gone, too old, or another bot's.
    pub fn take(&self, id: &str, bot_id: &str) -> Option<Value> {
        static ID: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\A[0-9a-f-]{36}\z").expect("run id"));
        if !ID.is_match(id) {
            return None;
        }
        let seen = read(&self.file(id))?;
        let created = seen["createdAt"].as_i64().unwrap_or_default();
        if seen["botId"] != bot_id || (self.now)() - created > ttl(Some(&seen)) {
            return None;
        }
        let taken = PathBuf::from(format!(
            "{}.taken-{}",
            self.file(id).display(),
            (self.now)()
        ));
        fs::rename(self.file(id), &taken).ok()?;
        let state = read(&taken);
        let _ = fs::remove_file(&taken);
        state
    }
}

/// Each saved burger's recent runs, newest first.
pub struct RunHistory {
    dir: PathBuf,
    now: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl RunHistory {
    pub fn new(dir: PathBuf, now: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        Self {
            dir,
            now: Box::new(now),
        }
    }

    fn file(&self) -> PathBuf {
        self.dir.join("history.json")
    }

    fn read(&self) -> Map<String, Value> {
        match read(&self.file()) {
            Some(Value::Object(ledger)) => ledger,
            _ => Map::new(),
        }
    }

    fn write(&self, ledger: Map<String, Value>) -> std::io::Result<()> {
        let mut names: Vec<(String, Value)> = ledger.into_iter().collect();
        let newest = |runs: &Value| runs[0]["at"].as_f64().unwrap_or(0.0);
        names.sort_by(|a, b| {
            newest(&b.1)
                .partial_cmp(&newest(&a.1))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        names.truncate(NAMES_KEPT);
        let ledger: Map<String, Value> = names.into_iter().collect();
        write(&self.dir, &self.file(), &Value::Object(ledger).to_string())
    }

    /// Notes where the run `envelope` stands; a run never fails because this could not be written.
    pub fn record(&self, name: &str, bot_id: &str, thread_id: &str, envelope: &Value) {
        let mut ledger = self.read();
        let runs: Vec<Value> = ledger
            .get(name)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let run = envelope["run"].as_str().unwrap_or_default();
        let before = runs.iter().find(|one| one["run"] == run).cloned();
        let steps: Vec<Value> = match envelope["steps"].as_array().filter(|steps| !steps.is_empty()) {
            Some(steps) => steps.iter().map(|step| json!({ "id": step["id"], "label": step["label"], "state": step["state"] })).collect(),
            None => before.as_ref().and_then(|before| before["steps"].as_array().cloned()).unwrap_or_default(),
        };
        let error = envelope.get("error").filter(|error| !error.is_null());
        let status = if error.is_some() {
            "failed"
        } else if envelope["status"] == "needs_input" {
            "waiting"
        } else if envelope["status"] == "cancelled" {
            "cancelled"
        } else {
            "ok"
        };
        let now = (self.now)();
        let mut record = Map::new();
        record.insert("run".into(), json!(run));
        record.insert("name".into(), json!(name));
        record.insert("botId".into(), json!(bot_id));
        record.insert("threadId".into(), json!(thread_id));
        record.insert(
            "startedAt".into(),
            before
                .as_ref()
                .and_then(|before| before.get("startedAt").cloned())
                .unwrap_or(json!(now)),
        );
        record.insert("at".into(), json!(now));
        record.insert("status".into(), json!(status));
        record.insert("steps".into(), Value::Array(steps.clone()));
        if let Some(error) = error {
            let step = error["step"].as_str().unwrap_or_default();
            let label = error["step"]
                .as_str()
                .and_then(|id| steps.iter().find(|one| one["id"] == id))
                .map_or(json!(""), |one| one["label"].clone());
            let message = crate::data::js_slice(error["message"].as_str().unwrap_or_default(), 300);
            record.insert(
                "failed".into(),
                json!({ "step": step, "label": label, "error": message }),
            );
        }
        if let Some(defaults) = envelope["defaults"]
            .as_array()
            .filter(|defaults| !defaults.is_empty())
        {
            record.insert(
                "defaults".into(),
                Value::Array(defaults.iter().map(|one| one["name"].clone()).collect()),
            );
        } else if let Some(defaults) = before
            .as_ref()
            .and_then(|before| before.get("defaults"))
            .filter(|defaults| !defaults.is_null())
        {
            record.insert("defaults".into(), defaults.clone());
        }
        if let Some(fixed) = before
            .as_ref()
            .and_then(|before| before.get("fixedBy"))
            .filter(|fixed| !fixed.is_null())
        {
            record.insert("fixedBy".into(), fixed.clone());
        }
        let failed_before = before
            .as_ref()
            .and_then(|before| before["failed"]["step"].as_str())
            .filter(|step| !step.is_empty());
        if let Some(failed) = failed_before
            && steps
                .iter()
                .any(|step| step["id"] == failed && step["state"] == "done")
        {
            record.insert("fixedBy".into(), json!(failed));
        }
        let mut next = vec![Value::Object(record)];
        next.extend(runs.into_iter().filter(|one| one["run"] != run));
        next.truncate(RUNS_KEPT);
        ledger.insert(name.to_owned(), Value::Array(next));
        let _ = self.write(ledger);
    }

    /// The burger's recent runs, newest first, by the bots in `bot_ids` (every bot when None). A run still waiting a day
    /// after its pause can no longer be resumed: it shows as stopped.
    pub fn list(&self, name: &str, bot_ids: Option<&[String]>) -> Vec<Value> {
        let now = (self.now)();
        self.read()
            .get(name)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|one| {
                bot_ids.is_none_or(|ids| ids.iter().any(|id| one["botId"] == id.as_str()))
            })
            .map(|mut one| {
                if one["status"] == "waiting"
                    && now - one["at"].as_i64().unwrap_or_default() > RUN_STATE_TTL_MS
                {
                    one["status"] = json!("cancelled");
                }
                one
            })
            .collect()
    }
}
