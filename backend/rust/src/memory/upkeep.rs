//! Memory upkeep without a model: expired notes go to the archive and exact duplicates leave, and the last run is kept in
//! `memory-upkeep.json`. Pinned Node: server/memory-upkeep.ts (`runTidy` where the engine makes no background call,
//! `status`), server/memory-tidy.ts, `openMemoryLocation` of server/memory-store.ts.

use super::journal::{By, MemoryJournal};
use super::store::{Failure, MEMORY_INDEX, locale_compare, write_atomic};
use super::update::{
    ARCHIVE_TOPIC, Entry, dropping_lines, fact_identity, is_expired, parse_entries,
};
use crate::template_privacy::redact_credentials;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

pub const NO_TEXT_ENGINE: &str = "This bot's engine cannot make the quick background model call upkeep uses, so only expired notes and exact duplicates are tidied.";
const OPENER_LIMIT: Duration = Duration::from_secs(3);
/// What a file manager needs to reach the person's desktop session; the server's own settings stay out.
const OPENER_ENV: [&str; 8] = [
    "PATH",
    "HOME",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "XDG_RUNTIME_DIR",
    "XDG_CURRENT_DESKTOP",
    "DBUS_SESSION_BUS_ADDRESS",
];

/// `upkeepEnabled`, over the bot's stored record.
pub fn enabled(bot: &Value) -> bool {
    bot["memoryUpkeep"] != false && bot["memoryEnabled"] != false
}

struct Tidied {
    text: String,
    archived: Vec<String>,
    expired: usize,
    duplicates: usize,
}

/// `duplicatesOf`: of the entries that say the same, all but the newest, and of two from one day the lower one stays.
fn duplicates_of(live: &[&Entry]) -> HashSet<usize> {
    let mut groups: HashMap<String, Vec<&Entry>> = HashMap::new();
    for entry in live {
        let key = fact_identity(&entry.body);
        if !key.is_empty() {
            groups.entry(key).or_default().push(entry);
        }
    }
    groups
        .into_values()
        .flat_map(|mut group| {
            group.sort_by(|a, b| b.date.cmp(&a.date).then(b.line.cmp(&a.line)));
            group
                .into_iter()
                .skip(1)
                .map(|entry| entry.line)
                .collect::<Vec<_>>()
        })
        .collect()
}

/// `planTidy` and `applyTidy` with no contradictions; `None` where nothing changes.
fn tidied(text: &str, today: &str) -> Option<Tidied> {
    let entries = parse_entries(text);
    let expired: Vec<&Entry> = entries
        .iter()
        .filter(|entry| is_expired(entry, today))
        .collect();
    let live: Vec<&Entry> = entries
        .iter()
        .filter(|entry| !entry.struck && !is_expired(entry, today))
        .collect();
    let duplicates = duplicates_of(&live);
    if expired.is_empty() && duplicates.is_empty() {
        return None;
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let archived = expired
        .iter()
        .map(|entry| {
            let mut kept = vec![format!("{} · expired {today}", entry.raw)];
            kept.extend(
                lines[entry.line + 1..entry.end]
                    .iter()
                    .map(|line| (*line).to_owned()),
            );
            kept.join("\n")
        })
        .collect();
    let mut dropped = duplicates.clone();
    dropped.extend(expired.iter().flat_map(|entry| entry.line..entry.end));
    Some(Tidied {
        text: dropping_lines(text, &dropped),
        archived,
        expired: expired.len(),
        duplicates: duplicates.len(),
    })
}

/// The bots' upkeep over their files, and its last runs.
pub struct Upkeep {
    journal: Arc<MemoryJournal>,
    running: Mutex<()>,
}

impl Upkeep {
    pub fn new(journal: Arc<MemoryJournal>) -> Self {
        Self {
            journal,
            running: Mutex::default(),
        }
    }

    pub fn journal(&self) -> &MemoryJournal {
        &self.journal
    }

    fn state_path(&self) -> PathBuf {
        self.journal.files().data_dir().join("memory-upkeep.json")
    }

    fn state(&self) -> Map<String, Value> {
        std::fs::read(self.state_path())
            .ok()
            .and_then(|bytes| {
                crate::json_input::from_str::<Value>(&String::from_utf8_lossy(&bytes)).ok()
            })
            .and_then(|state| match state {
                Value::Object(state) if state.get("bots").is_some_and(Value::is_object) => {
                    Some(state)
                }
                _ => None,
            })
            .unwrap_or_else(|| Map::from_iter([("bots".to_owned(), json!({}))]))
    }

    /// `status`: the last runs. No background call is made from here, so there are no model steps.
    pub fn status(&self, bot: &str) -> Map<String, Value> {
        let state = self.state();
        let mut status = Map::new();
        for key in ["lastTidy", "lastCapture", "lastDream"] {
            if let Some(last) = state["bots"]
                .get(bot)
                .and_then(|kept| kept.get(key))
                .filter(|last| last.is_object())
            {
                status.insert(key.to_owned(), last.clone());
            }
        }
        status.insert("modelSteps".into(), json!(false));
        status
    }

    /// `runTidy` for a bot whose engine makes no background call. One tidy runs at a time.
    pub fn tidy(&self, bot: &str, today: &str, now_ms: i64) -> Result<Value, Failure> {
        let _running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        let files = self.journal.files();
        files.ensure_workspace(bot)?;
        let (mut expired, mut duplicates) = (0, 0);
        let mut topics = files.topic_names(bot);
        topics.retain(|name| name != ARCHIVE_TOPIC);
        topics.sort_by(|a, b| locale_compare(a, b));
        for topic in std::iter::once(None).chain(topics.into_iter().map(Some)) {
            let path = topic
                .as_ref()
                .map_or_else(|| MEMORY_INDEX.to_owned(), |name| format!("memory/{name}"));
            let Some(before) = files.read_regular(bot, &path) else {
                continue;
            };
            let Some(done) = tidied(&before, today) else {
                continue;
            };
            // The archive is written first: a line is never out of its file before it is in the archive.
            self.archive(bot, &done.archived)?;
            match &topic {
                Some(name) => files.write_topic(bot, name, &done.text)?,
                None => write_atomic(
                    &files.workspace_dir(bot).join(MEMORY_INDEX),
                    &redact_credentials(&done.text, &[]),
                )?,
            }
            self.record(bot, &path, Some(&before));
            expired += done.expired;
            duplicates += done.duplicates;
        }
        let report = json!({
            "at": now_ms,
            "expired": expired,
            "duplicates": duplicates,
            "superseded": 0,
            "deferred": 0,
            "contradictionsChecked": false,
            "topicChecks": 0,
            "topicsDeferred": 0,
            "note": NO_TEXT_ENGINE,
        });
        self.keep(bot, &report);
        Ok(report)
    }

    fn record(&self, bot: &str, path: &str, before: Option<&str>) {
        let after = self.journal.files().read_regular(bot, path);
        let by = By {
            actor: "upkeep",
            via: "tidy",
            thread_id: None,
        };
        self.journal
            .record(bot, path, &by, before, after.as_deref());
    }

    fn archive(&self, bot: &str, lines: &[String]) -> Result<(), Failure> {
        if lines.is_empty() {
            return Ok(());
        }
        let path = format!("memory/{ARCHIVE_TOPIC}");
        let before = self.journal.files().read_regular(bot, &path);
        self.journal.files().append_archive(bot, lines)?;
        self.record(bot, &path, before.as_deref());
        Ok(())
    }

    /// A report that cannot be written is only not shown later, as on Node.
    fn keep(&self, bot: &str, report: &Value) {
        let mut state = self.state();
        if !state["bots"][bot].is_object() {
            state["bots"][bot] = json!({});
        }
        state["bots"][bot]["lastTidy"] = report.clone();
        if let Ok(text) = serde_json::to_string_pretty(&Value::Object(state)) {
            let _ = write_atomic(&self.state_path(), &format!("{text}\n"));
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Obsidian,
    Folder,
}

/// `openMemoryLocation`: the bot's memory folder in Obsidian or the file manager of this computer. No shell, and nothing
/// from the request in the command. `Err` holds what the person is told.
pub async fn open_location(folder: &Path, target: Target) -> Result<(), String> {
    let location = match target {
        Target::Folder => folder.display().to_string(),
        Target::Obsidian => format!(
            "obsidian://open?path={}",
            encoded(&folder.display().to_string())
        ),
    };
    let program = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "xdg-open"
    };
    if matches!(run(program, &location).await, Ok(true)) {
        return Ok(());
    }
    let folder = folder.display();
    Err(match target {
        Target::Obsidian => {
            format!("Obsidian did not open. Is it installed? The folder is {folder}")
        }
        Target::Folder => format!("The file manager did not open. The folder is {folder}"),
    })
}

async fn run(program: &str, location: &str) -> io::Result<bool> {
    let mut child = tokio::process::Command::new(program)
        .arg(location)
        .env_clear()
        .envs(
            OPENER_ENV
                .iter()
                .filter_map(|name| Some((*name, std::env::var_os(name)?))),
        )
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    match tokio::time::timeout(OPENER_LIMIT, child.wait()).await {
        Ok(status) => Ok(status?.success()),
        Err(_) => Ok(false),
    }
}

/// `encodeURIComponent`.
fn encoded(text: &str) -> String {
    text.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::MemoryFiles;
    use super::*;
    use std::fs;

    const TODAY: &str = "2026-12-25";

    fn upkeep(dir: &Path) -> Upkeep {
        let files = Arc::new(MemoryFiles::new(dir.to_owned()));
        files.ensure_workspace("b1").unwrap();
        Upkeep::new(Arc::new(MemoryJournal::new(files)))
    }

    #[test]
    fn expired_notes_reach_the_archive_and_the_newer_of_two_equal_notes_stays() {
        let dir = tempfile::tempdir().unwrap();
        let upkeep = upkeep(dir.path());
        let folder = upkeep.journal().files().workspace_dir("b1");
        fs::write(
            folder.join(MEMORY_INDEX),
            "# Notes\n- 2026-01-02 · from chat · likes tea\n- 2026-03-01 · from chat · likes tea.\n- 2026-04-01 · from chat · in Rome · until 2026-05-01\n  with a dog\nloose\n",
        )
        .unwrap();
        fs::write(
            folder.join("memory/work.md"),
            "- 2026-02-01 · from chat · sale on · until 2026-02-09\n",
        )
        .unwrap();
        let report = upkeep.tidy("b1", TODAY, 7).unwrap();
        assert_eq!(
            (&report["expired"], &report["duplicates"]),
            (&json!(2), &json!(1))
        );
        assert_eq!(
            fs::read_to_string(folder.join(MEMORY_INDEX)).unwrap(),
            "# Notes\n- 2026-03-01 · from chat · likes tea.\nloose\n"
        );
        assert_eq!(
            fs::read_to_string(folder.join("memory/archive.md")).unwrap(),
            "- 2026-04-01 · from chat · in Rome · until 2026-05-01 · expired 2026-12-25\n  with a dog\n- 2026-02-01 · from chat · sale on · until 2026-02-09 · expired 2026-12-25\n"
        );
        assert_eq!(upkeep.journal().read("b1", 50.0).len(), 4);
        assert_eq!(upkeep.status("b1")["lastTidy"], report);
        assert_eq!(upkeep.tidy("b1", TODAY, 8).unwrap()["expired"], 0);
    }

    #[test]
    fn another_bots_reports_and_a_nodes_other_fields_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let upkeep = upkeep(dir.path());
        fs::write(
            dir.path().join("memory-upkeep.json"),
            r#"{"bots":{"b1":{"core":["x"],"dreamedTo":3},"b2":{"lastDream":{"at":1}}}}"#,
        )
        .unwrap();
        upkeep.tidy("b1", TODAY, 7).unwrap();
        let state = upkeep.state();
        assert_eq!(state["bots"]["b1"]["core"], json!(["x"]));
        assert_eq!(state["bots"]["b1"]["dreamedTo"], 3);
        assert_eq!(upkeep.status("b2")["lastDream"], json!({"at": 1}));
        assert_eq!(upkeep.status("none").len(), 1);
    }

    #[test]
    fn a_folders_path_is_encoded_for_obsidian() {
        assert_eq!(encoded("/a b/ü&x"), "%2Fa%20b%2F%C3%BC%26x");
        assert!(enabled(&json!({})));
        assert!(!enabled(&json!({"memoryUpkeep": false})));
        assert!(!enabled(&json!({"memoryEnabled": false})));
    }
}
