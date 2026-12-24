//! `syncMemoryIndex` and `recallMemory` of pinned Node (`workspace.ts`, `message-db.ts`): a bot's memory files in the
//! `memory_files` table of `messages.db` and their `memory_fts` index, searched one bot at a time.

use std::collections::HashMap;
use std::fs;
use std::sync::{LazyLock, Mutex};

use regex::Regex;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

use super::store::{MemoryFiles, is_topic_name, modified_ms};
use super::update::{is_memory_seed, without_expired, without_superseded};
use crate::harness_mcp::tidy_snippet;

const SNIPPET_TOKENS: usize = 48;
const DATES_KEPT: usize = 512;

struct OnDisk {
    path: String,
    mtime_ms: i64,
    bytes: i64,
}

fn regular(path: &std::path::Path) -> Option<fs::Metadata> {
    fs::symlink_metadata(path)
        .ok()
        .filter(fs::Metadata::is_file)
}

fn names_in(dir: &std::path::Path, keep: impl Fn(&str) -> bool) -> Vec<String> {
    if !fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()) {
        return Vec::new();
    }
    let mut names: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| keep(name))
        .collect();
    names.sort();
    names
}

fn is_log_name(name: &str) -> bool {
    static LOG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\d{4}-\d{2}-\d{2}\.md$").expect("log file name"));
    LOG.is_match(name)
}

/// `memoryFilesOnDisk`, regular files only, as the server reads memory.
fn files_on_disk(files: &MemoryFiles, bot_id: &str) -> Vec<OnDisk> {
    let root = files.workspace_dir(bot_id);
    let memory = root.join("memory");
    let names = std::iter::once("MEMORY.md".to_owned())
        .chain(
            names_in(&memory, is_topic_name)
                .into_iter()
                .map(|name| format!("memory/{name}")),
        )
        .chain(
            names_in(&memory.join("log"), is_log_name)
                .into_iter()
                .map(|name| format!("memory/log/{name}")),
        );
    names
        .filter_map(|path| {
            let meta = regular(&root.join(&path))?;
            Some(OnDisk {
                mtime_ms: modified_ms(&meta).trunc() as i64,
                bytes: meta.len() as i64,
                path,
            })
        })
        .collect()
}

fn searchable_text(path: &str, text: &str, today: &str) -> String {
    if path == "MEMORY.md" && is_memory_seed(text) {
        return String::new();
    }
    if path == "memory/archive.md" || path.starts_with("memory/log/") {
        return text.to_owned();
    }
    without_superseded(&without_expired(text, today))
}

/// `cjkSearchText`: a U+200B between each CJK run and a letter or digit beside it, so unicode61 splits them.
fn cjk_search_text(text: &str) -> Option<String> {
    static CJK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}ーｰﾞﾟ]$")
            .expect("CJK character class")
    });
    static WORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[\p{L}\p{N}]$").expect("letter or number character class"));
    if text.is_ascii() {
        return None;
    }
    let mut indexed = String::new();
    let (mut left_cjk, mut left_word, mut saw_cjk) = (false, false, false);
    for ch in text.chars() {
        let mut buf = [0; 4];
        let current = ch.encode_utf8(&mut buf);
        let cjk = CJK.is_match(current);
        let word = WORD.is_match(current);
        if (left_cjk && word) || (left_word && cjk) {
            indexed.push('\u{200b}');
        }
        indexed.push(ch);
        left_cjk = cjk;
        left_word = word;
        saw_cjk |= cjk;
    }
    saw_cjk.then_some(indexed)
}

fn read_regular(path: &std::path::Path) -> Option<String> {
    regular(path)?;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        rustix::fs::OFlags::NOFOLLOW.bits() as i32,
    );
    let mut file = options.open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    std::io::Read::read_to_string(&mut file, &mut text).ok()?;
    Some(text)
}

/// The date each bot's index was last brought up to, so a new day drops what expired overnight.
#[derive(Default)]
pub struct MemoryIndex {
    dates: Mutex<Vec<(String, String)>>,
}

impl MemoryIndex {
    /// `syncMemoryIndex` inside the writer's transaction `db`. A file that cannot be read keeps its last indexed text.
    pub fn sync(
        &self,
        db: &Connection,
        files: &MemoryFiles,
        bot_id: &str,
        today: &str,
    ) -> rusqlite::Result<()> {
        let date_changed = !self
            .dates
            .lock()
            .expect("memory index dates")
            .iter()
            .any(|(bot, date)| bot == bot_id && date == today);
        let mut indexed: HashMap<String, (i64, i64)> = HashMap::new();
        {
            let mut statement = db.prepare_cached(
                "SELECT path, mtime_ms, bytes FROM memory_files WHERE bot_id = ?",
            )?;
            let rows = statement.query_map([bot_id], |row| {
                Ok((row.get(0)?, (row.get(1)?, row.get(2)?)))
            })?;
            for row in rows {
                let (path, stat): (String, (i64, i64)) = row?;
                indexed.insert(path, stat);
            }
        }
        let root = files.workspace_dir(bot_id);
        for file in files_on_disk(files, bot_id) {
            let known = indexed.remove(&file.path);
            if !date_changed && known == Some((file.mtime_ms, file.bytes)) {
                continue;
            }
            let Some(text) = read_regular(&root.join(&file.path)) else {
                continue;
            };
            let text = searchable_text(&file.path, &text, today);
            db.prepare_cached(
                "INSERT INTO memory_files (bot_id, path, text, mtime_ms, bytes, search_text) VALUES (?, ?, ?, ?, ?, ?) \
                 ON CONFLICT(bot_id, path) DO UPDATE SET text = excluded.text, mtime_ms = excluded.mtime_ms, \
                 bytes = excluded.bytes, search_text = excluded.search_text",
            )?
            .execute(params![bot_id, file.path, text, file.mtime_ms, file.bytes, cjk_search_text(&text)])?;
        }
        for gone in indexed.keys() {
            db.prepare_cached("DELETE FROM memory_files WHERE bot_id = ? AND path = ?")?
                .execute(params![bot_id, gone])?;
        }
        let mut dates = self.dates.lock().expect("memory index dates");
        match dates.iter_mut().find(|(bot, _)| bot == bot_id) {
            Some((_, date)) => *date = today.to_owned(),
            None => {
                if dates.len() >= DATES_KEPT {
                    dates.remove(0);
                }
                dates.push((bot_id.to_owned(), today.to_owned()));
            }
        }
        Ok(())
    }
}

/// `recallMemory(query, botId, limit, "all")` with `fts` from `fts_query`: `{ file, at, snippet }` rows.
pub fn recall(
    db: &Connection,
    fts: &str,
    bot_id: &str,
    limit: usize,
) -> rusqlite::Result<Vec<Value>> {
    let sql = format!(
        "SELECT f.path, f.mtime_ms, snippet(memory_fts, 0, '[', ']', '…', {SNIPPET_TOKENS}) AS snippet \
         FROM memory_fts JOIN memory_files f ON f.rowid = memory_fts.rowid \
         WHERE memory_fts MATCH ? AND f.bot_id = ? ORDER BY bm25(memory_fts), f.mtime_ms DESC LIMIT ?"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let rows = statement.query_map(params![fts, bot_id, limit as i64], |row| {
        let snippet: String = row.get(2)?;
        Ok(json!({ "file": row.get::<_, String>(0)?, "at": row.get::<_, i64>(1)?, "snippet": tidy_snippet(&snippet) }))
    })?;
    rows.collect()
}
