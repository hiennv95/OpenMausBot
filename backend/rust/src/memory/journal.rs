//! Pinned Node's `server/memory-journal.ts`: every change to a bot's memory files as a row with its diff and the text it
//! replaced, and Undo of one change on top of the changes made after it.
//!
//! Security: the journal is kept outside the bot's folder, so the bot it audits cannot rewrite it.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use regex::Regex;
use serde_json::{Map, Value, json};

use super::store::{Doc, Failure, MEMORY_FILE_MAX_BYTES, MEMORY_INDEX, MemoryFiles, hash_text};
use crate::data::{js_len, js_slice};
use crate::template_privacy::redact_credentials;

pub const DIFF_CAP: usize = 8_000;
pub const BEFORE_CAP: usize = 512 * 1024;
const MAX_JOURNAL_READ_BYTES: u64 = 8 * 1024 * 1024;
pub const JOURNAL_MAX_BYTES: u64 = 32 * 1024 * 1024;
const MAX_ROWS: usize = 500;
const LCS_CELL_CAP: usize = 4_000_000;
const CONTEXT: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tag {
    Same,
    Drop,
    Add,
}

fn edit_script(full_a: &[&str], full_b: &[&str]) -> Vec<(Tag, String)> {
    let mut shared = 0;
    while shared < full_a.len() && shared < full_b.len() && full_a[shared] == full_b[shared] {
        shared += 1;
    }
    let mut ops: Vec<(Tag, String)> = full_a[..shared]
        .iter()
        .map(|line| (Tag::Same, (*line).to_owned()))
        .collect();
    let (a, b) = (&full_a[shared..], &full_b[shared..]);
    if a.len() * b.len() > LCS_CELL_CAP {
        ops.extend(a.iter().map(|line| (Tag::Drop, (*line).to_owned())));
        ops.extend(b.iter().map(|line| (Tag::Add, (*line).to_owned())));
        return ops;
    }
    let cols = b.len() + 1;
    let mut table = vec![0u32; (a.len() + 1) * cols];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            table[i * cols + j] = if a[i] == b[j] {
                table[(i + 1) * cols + j + 1] + 1
            } else {
                table[(i + 1) * cols + j].max(table[i * cols + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            ops.push((Tag::Same, a[i].to_owned()));
            i += 1;
            j += 1;
        } else {
            let drop = table[(i + 1) * cols + j];
            let add = table[i * cols + j + 1];
            let drops_words_for_a_blank = !js_trim(a[i]).is_empty() && js_trim(b[j]).is_empty();
            if drop > add || (drop == add && !drops_words_for_a_blank) {
                ops.push((Tag::Drop, a[i].to_owned()));
                i += 1;
            } else {
                ops.push((Tag::Add, b[j].to_owned()));
                j += 1;
            }
        }
    }
    ops.extend(a[i..].iter().map(|line| (Tag::Drop, (*line).to_owned())));
    ops.extend(b[j..].iter().map(|line| (Tag::Add, (*line).to_owned())));
    ops
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}')
}

fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    lines
}

pub struct UnifiedDiff {
    pub text: String,
    pub added: usize,
    pub removed: usize,
}

/// `unifiedDiff`.
pub fn unified_diff(before: &str, after: &str, path: &str) -> UnifiedDiff {
    if before == after {
        return UnifiedDiff {
            text: String::new(),
            added: 0,
            removed: 0,
        };
    }
    let ops = edit_script(&split_lines(before), &split_lines(after));
    let added = ops.iter().filter(|(tag, _)| *tag == Tag::Add).count();
    let removed = ops.iter().filter(|(tag, _)| *tag == Tag::Drop).count();
    let changes: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, (tag, _))| *tag != Tag::Same)
        .map(|(index, _)| index)
        .collect();
    let mut hunks = Vec::new();
    let mut index = 0;
    while index < changes.len() {
        let mut last_change = changes[index];
        let mut next = index + 1;
        while next < changes.len() && changes[next] - last_change <= CONTEXT * 2 + 1 {
            last_change = changes[next];
            next += 1;
        }
        hunks.push((
            changes[index].saturating_sub(CONTEXT),
            (ops.len() - 1).min(last_change + CONTEXT),
        ));
        index = next;
    }
    let mut lines = vec![format!("--- a/{path}"), format!("+++ b/{path}")];
    let (mut old_line, mut new_line, mut cursor) = (1usize, 1usize, 0usize);
    let advance = |cursor: usize, old_line: &mut usize, new_line: &mut usize| {
        if ops[cursor].0 != Tag::Add {
            *old_line += 1;
        }
        if ops[cursor].0 != Tag::Drop {
            *new_line += 1;
        }
    };
    for (start, end) in hunks {
        while cursor < start {
            advance(cursor, &mut old_line, &mut new_line);
            cursor += 1;
        }
        let slice = &ops[start..=end];
        let old_count = slice.iter().filter(|(tag, _)| *tag != Tag::Add).count();
        let new_count = slice.iter().filter(|(tag, _)| *tag != Tag::Drop).count();
        let anchor = |count: usize, line: usize| if count > 0 { line } else { line - 1 };
        lines.push(format!(
            "@@ -{},{old_count} +{},{new_count} @@",
            anchor(old_count, old_line),
            anchor(new_count, new_line)
        ));
        for (tag, line) in slice {
            let mark = match tag {
                Tag::Same => ' ',
                Tag::Drop => '-',
                Tag::Add => '+',
            };
            lines.push(format!("{mark}{line}"));
        }
        while cursor <= end {
            advance(cursor, &mut old_line, &mut new_line);
            cursor += 1;
        }
    }
    let mut text = lines.join("\n");
    if js_len(&text) > DIFF_CAP {
        text = format!("{}\n… (diff cut here)", js_slice(&text, DIFF_CAP));
    }
    UnifiedDiff {
        text,
        added,
        removed,
    }
}

#[derive(Debug, Clone)]
struct Hunk {
    start: usize,
    end: usize,
    lines: Vec<String>,
    later: bool,
}

fn line_hunks(from: &[&str], to: &[&str], later: bool) -> Vec<Hunk> {
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut at = 0;
    let mut open = false;
    for (tag, line) in edit_script(from, to) {
        if tag == Tag::Same {
            open = false;
            at += 1;
            continue;
        }
        if !open {
            hunks.push(Hunk {
                start: at,
                end: at,
                lines: Vec::new(),
                later,
            });
            open = true;
        }
        let hunk = hunks.last_mut().expect("an open hunk");
        if tag == Tag::Drop {
            at += 1;
            hunk.end = at;
        } else {
            hunk.lines.push(line);
        }
    }
    hunks
}

fn counts<'a>(lines: impl IntoIterator<Item = &'a str>) -> HashMap<&'a str, i64> {
    let mut count = HashMap::new();
    for line in lines {
        *count.entry(line).or_insert(0) += 1;
    }
    count
}

fn reverses_exactly(before: &[&str], after: &[&str], current: &[&str], result: &[String]) -> bool {
    let had = counts(before.iter().copied());
    let left = counts(after.iter().copied());
    let now = counts(current.iter().copied());
    let got = counts(result.iter().map(String::as_str));
    let get = |map: &HashMap<&str, i64>, line: &str| map.get(line).copied().unwrap_or(0);
    before.iter().chain(after).all(|line| {
        let current = get(&now, line);
        let expected = (current - get(&left, line) + get(&had, line)).max(0);
        if js_trim(line).is_empty() {
            get(&got, line) <= expected.max(current)
        } else {
            get(&got, line) == expected
        }
    })
}

fn is_heading(line: &str) -> bool {
    static HEADING: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^ {0,3}#{1,6}\s").expect("heading"));
    HEADING.is_match(line)
}

fn first_line(hunk: &Hunk) -> &str {
    hunk.lines
        .iter()
        .find(|line| !js_trim(line).is_empty())
        .map_or("", String::as_str)
}

fn opens_section(hunk: &Hunk) -> bool {
    is_heading(first_line(hunk))
}

fn lost_its_heading(base: &[&str], restore: &Hunk, later: &[Hunk]) -> bool {
    if restore.start != restore.end || opens_section(restore) {
        return false;
    }
    let mut heading = restore.start as i64 - 1;
    while heading >= 0 && !is_heading(base[heading as usize]) {
        heading -= 1;
    }
    later.iter().any(|hunk| {
        (hunk.start as i64 <= heading && heading < hunk.end as i64)
            || (hunk.start as i64 > heading
                && hunk.start < restore.start
                && hunk.lines.iter().any(|line| is_heading(line)))
    })
}

pub const UNDO_CHANGED_AGAIN: &str = "serverError.memory.undoChangedAgain";
pub const UNDO_ALREADY_BACK: &str = "serverError.memory.undoAlreadyBack";
const UNDO_DELETED_LATER: &str = "serverError.memory.undoDeletedLater";
const UNDO_INSEPARABLE: &str = "serverError.memory.undoInseparable";
const UNDO_NOTHING_LEFT: &str = "serverError.memory.undoNothingLeft";

/// The English line of each Undo refusal key, from pinned Node's `server/user-errors.ts`.
fn refusal_text(key: &str) -> &'static str {
    match key {
        UNDO_DELETED_LATER => "This file was deleted later. Undo the deletion first.",
        UNDO_INSEPARABLE => {
            "This file has changed since, and this change can no longer be separated from the newer ones. Edit the file instead."
        }
        UNDO_CHANGED_AGAIN => {
            "These lines were changed again later. Undo the newer change first, or edit the file."
        }
        UNDO_ALREADY_BACK => {
            "This line is already back in the file, so Undo would repeat it. Edit the file instead."
        }
        _ => "There is nothing left to undo: this change is no longer in the file.",
    }
}

/// `undoOnto`: `Err` holds the refusal's key.
pub fn undo_onto(before: &str, after: &str, current: &str) -> Result<String, &'static str> {
    static TEXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{L}\p{N}]").expect("text"));
    static FENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*(```|~~~)").expect("fence"));
    let base = split_lines(after);
    let current_lines = split_lines(current);
    let before_lines = split_lines(before);
    let later = line_hunks(&base, &current_lines, true);
    let done = |undo: &Hunk| {
        later.iter().any(|hunk| {
            hunk.start == undo.start
                && hunk.end == undo.end
                && (!undo.lines.is_empty() || hunk.lines.is_empty())
                && undo
                    .lines
                    .iter()
                    .enumerate()
                    .all(|(k, line)| hunk.lines.get(k) == Some(line))
        })
    };
    let undo: Vec<Hunk> = line_hunks(&base, &before_lines, false)
        .into_iter()
        .filter(|hunk| !done(hunk))
        .collect();
    if undo.is_empty() {
        return Ok(current.to_owned());
    }
    if undo
        .iter()
        .any(|a| later.iter().any(|b| a.start < b.end && b.start < a.end))
    {
        return Err(UNDO_CHANGED_AGAIN);
    }
    let added: std::collections::HashSet<&str> = later
        .iter()
        .flat_map(|hunk| hunk.lines.iter().map(String::as_str))
        .collect();
    let identifies_text = |line: &str| TEXT.is_match(line) && !FENCE.is_match(line);
    if undo.iter().any(|hunk| {
        hunk.lines
            .iter()
            .any(|line| identifies_text(line) && added.contains(line.as_str()))
    }) {
        return Err(UNDO_ALREADY_BACK);
    }
    if undo
        .iter()
        .any(|hunk| lost_its_heading(&base, hunk, &later))
    {
        return Err(UNDO_CHANGED_AGAIN);
    }
    let adds_section =
        |hunk: &Hunk| hunk.start > 0 && opens_section(hunk) && !base.contains(&first_line(hunk));
    let rank = |hunk: &Hunk| (if adds_section(hunk) { 2 } else { 0 }) + usize::from(hunk.later);
    let mut all: Vec<Hunk> = undo.iter().chain(&later).cloned().collect();
    all.sort_by(|a, b| {
        a.start
            .cmp(&b.start)
            .then(a.end.cmp(&b.end))
            .then(rank(a).cmp(&rank(b)))
    });
    let mut lines: Vec<String> = Vec::new();
    let mut at = 0;
    for hunk in &all {
        lines.extend(base[at..hunk.start].iter().map(|line| (*line).to_owned()));
        lines.extend(hunk.lines.iter().cloned());
        at = hunk.end;
    }
    lines.extend(base[at..].iter().map(|line| (*line).to_owned()));
    if !reverses_exactly(&before_lines, &base, &current_lines, &lines) {
        return Err(UNDO_CHANGED_AGAIN);
    }
    let reference = if current.is_empty() { before } else { current };
    let joined = lines.join("\n");
    Ok(if !lines.is_empty() && reference.ends_with('\n') {
        format!("{joined}\n")
    } else {
        joined
    })
}

fn is_entry(value: &Value) -> bool {
    value.get("id").is_some_and(Value::is_string)
        && value.get("at").is_some_and(Value::is_number)
        && value.get("path").is_some_and(Value::is_string)
        && value.get("kind").is_some_and(Value::is_string)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

/// Who changed a memory file and how: `actor` is `bot`, `person`, `import` or `upkeep`.
pub struct By<'a> {
    pub actor: &'a str,
    pub via: &'a str,
    pub thread_id: Option<&'a str>,
}

/// A refused Undo: its status and the body the route answers.
#[derive(Debug, Clone, PartialEq)]
pub struct Refusal {
    pub status: u16,
    pub body: Value,
}

impl Refusal {
    fn plain(status: u16, error: &str) -> Self {
        Self {
            status,
            body: json!({ "error": error }),
        }
    }

    fn keyed(key: &'static str) -> Self {
        Self {
            status: 409,
            body: json!({ "error": refusal_text(key), "errorKey": key }),
        }
    }
}

/// The journal of every bot's memory changes, under `<data>/memory-journal`.
pub struct MemoryJournal {
    files: Arc<MemoryFiles>,
    dir: PathBuf,
    baselines: Mutex<HashMap<String, HashMap<String, String>>>,
    appending: Mutex<()>,
}

impl MemoryJournal {
    pub fn new(files: Arc<MemoryFiles>) -> Self {
        Self {
            dir: files.data_dir().join("memory-journal"),
            files,
            baselines: Mutex::default(),
            appending: Mutex::default(),
        }
    }

    pub fn files(&self) -> &MemoryFiles {
        &self.files
    }

    pub fn file(&self, bot_id: &str) -> PathBuf {
        self.dir.join(format!("{bot_id}.ndjson"))
    }

    fn baseline(&self, bot_id: &str, path: &str) -> Option<String> {
        self.baselines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(bot_id)
            .and_then(|known| known.get(path).cloned())
    }

    fn advance_baseline(&self, bot_id: &str, path: &str, after: Option<&str>) {
        let mut baselines = self
            .baselines
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let known = baselines.entry(bot_id.to_owned()).or_default();
        match after {
            Some(text) => {
                known.insert(path.to_owned(), text.to_owned());
            }
            None => {
                known.remove(path);
            }
        }
    }

    /// `forgetBotMemoryJournal`: a deleted bot's baselines.
    pub fn forget_bot(&self, bot_id: &str) {
        self.baselines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(bot_id);
    }

    /// Held over every change of a journal file.
    pub(super) fn turn(&self) -> std::sync::MutexGuard<'_, ()> {
        self.appending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// A journal write never fails the change it records.
    fn append(&self, bot_id: &str, entry: &Value) {
        let _turn = self.turn();
        let appended = (|| -> io::Result<()> {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&self.dir)?;
            }
            #[cfg(not(unix))]
            fs::create_dir_all(&self.dir)?;
            let mut options = fs::OpenOptions::new();
            options.create(true).append(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(self.file(bot_id))?;
            file.write_all(format!("{entry}\n").as_bytes())
        })();
        if let Err(error) = appended {
            eprintln!("memory-journal: could not append for {bot_id}: {error}");
        }
        self.trim(bot_id, JOURNAL_MAX_BYTES);
    }

    /// `trimMemoryJournal`: past `max_bytes` the oldest rows go; they sit outside the read window already.
    pub fn trim(&self, bot_id: &str, max_bytes: u64) -> bool {
        let file = self.file(bot_id);
        let Ok(size) = fs::metadata(&file).map(|meta| meta.len()) else {
            return false;
        };
        if size <= max_bytes {
            return false;
        }
        let Ok(text) = read_tail(&file, MAX_JOURNAL_READ_BYTES.min(max_bytes)) else {
            return false;
        };
        let kept = text.split_once('\n').map_or("", |(_, rest)| rest);
        let kept = if kept.trim().is_empty() { "" } else { kept };
        super::store::write_atomic(&file, kept).is_ok()
    }

    /// `readMemoryJournal`: the newest rows first.
    pub fn read(&self, bot_id: &str, limit: f64) -> Vec<Value> {
        let file = self.file(bot_id);
        let Ok(size) = fs::metadata(&file).map(|meta| meta.len()) else {
            return Vec::new();
        };
        let Ok(text) = read_tail(&file, MAX_JOURNAL_READ_BYTES) else {
            return Vec::new();
        };
        let cut = size > MAX_JOURNAL_READ_BYTES;
        let lines: Vec<&str> = text.split('\n').collect();
        let max_rows = (MAX_ROWS as f64).min(limit.max(1.0));
        let mut rows = Vec::new();
        for (index, line) in lines.iter().enumerate().rev() {
            if (rows.len() as f64) >= max_rows || (cut && index == 0) {
                break;
            }
            if line.is_empty() {
                continue;
            }
            if let Ok(value) = crate::json_input::from_str::<Value>(line)
                && is_entry(&value)
            {
                rows.push(value);
            }
        }
        rows
    }

    /// `recordMemoryChange`.
    pub fn record(
        &self,
        bot_id: &str,
        path: &str,
        by: &By<'_>,
        before: Option<&str>,
        after: Option<&str>,
    ) -> Option<Value> {
        if before == after {
            return None;
        }
        self.advance_baseline(bot_id, path, after);
        let kind = match (before, after) {
            (None, _) => "created",
            (_, None) => "deleted",
            _ => "edited",
        };
        let diff = unified_diff(before.unwrap_or(""), after.unwrap_or(""), path);
        let mut kept_before = None;
        let mut reason = None;
        if let Some(before) = before {
            let size = before.len();
            let is_log = path.starts_with("memory/log/");
            let over_limit = "The earlier version is over the size limit for memory files, so this change cannot be reverted.";
            let over = size > MEMORY_FILE_MAX_BYTES;
            if size > BEFORE_CAP {
                reason = Some(
                    "The earlier version was too large to keep, so this change cannot be reverted.",
                );
            } else if !is_log && over {
                reason = Some(over_limit);
            } else {
                let redacted = redact_credentials(before, &[]);
                if redacted != before {
                    reason = Some(
                        "The earlier version contained sensitive text that was hidden, so it cannot be restored exactly.",
                    );
                } else if over && size >= after.unwrap_or("").len() {
                    reason = Some(over_limit);
                }
                kept_before = Some(redacted);
            }
        }
        let mut entry = Map::new();
        entry.insert("id".into(), json!(uuid::Uuid::new_v4().to_string()));
        entry.insert("at".into(), json!(now_ms()));
        entry.insert("botId".into(), json!(bot_id));
        entry.insert("path".into(), json!(path));
        entry.insert("actor".into(), json!(by.actor));
        entry.insert("via".into(), json!(by.via));
        entry.insert("kind".into(), json!(kind));
        entry.insert("beforeHash".into(), json!(before.map(hash_text)));
        entry.insert("afterHash".into(), json!(after.map(hash_text)));
        entry.insert("before".into(), json!(kept_before));
        entry.insert("diff".into(), json!(redact_credentials(&diff.text, &[])));
        entry.insert("added".into(), json!(diff.added));
        entry.insert("removed".into(), json!(diff.removed));
        entry.insert("canRevert".into(), json!(reason.is_none()));
        if let Some(thread) = by.thread_id.filter(|thread| !thread.is_empty()) {
            entry.insert("threadId".into(), json!(thread));
        }
        if let Some(reason) = reason {
            entry.insert("revertUnavailableReason".into(), json!(reason));
        }
        let entry = Value::Object(entry);
        self.append(bot_id, &entry);
        Some(entry)
    }

    /// `journalMemoryWrite`.
    pub fn write(
        &self,
        bot_id: &str,
        path: &str,
        text: &str,
        by: &By<'_>,
        expected_hash: Option<&str>,
    ) -> Result<(Doc, Option<Value>), Failure> {
        let written = self.files.write_doc(bot_id, path, text, expected_hash)?;
        let entry = self.record(
            bot_id,
            path,
            by,
            written.before.as_deref(),
            Some(&written.after),
        );
        let doc = Doc {
            path: path.to_owned(),
            text: written.after,
            hash: written.hash,
            exists: true,
        };
        Ok((doc, entry))
    }

    /// `journalMemoryDelete`.
    pub fn delete(&self, bot_id: &str, path: &str, by: &By<'_>) -> Result<Option<Value>, Failure> {
        let before = self.files.delete_doc(bot_id, path)?;
        Ok(self.record(bot_id, path, by, before.as_deref(), None))
    }

    /// `revertMemoryChange`.
    pub fn revert(
        &self,
        bot_id: &str,
        entry_id: &str,
        thread_id: Option<&str>,
    ) -> Result<Result<(Option<Value>, Doc), Refusal>, Failure> {
        let rows = self.read(bot_id, MAX_ROWS as f64);
        let Some(entry) = rows.iter().find(|row| row["id"] == entry_id) else {
            return Ok(Err(Refusal::plain(404, "no such memory change")));
        };
        if entry["canRevert"] != true {
            let reason = entry["revertUnavailableReason"]
                .as_str()
                .unwrap_or("this change cannot be reverted");
            return Ok(Err(Refusal::plain(400, reason)));
        }
        let by = By {
            actor: "person",
            via: "revert",
            thread_id,
        };
        let path = entry["path"].as_str().unwrap_or_default().to_owned();
        let outcome = (|| -> Result<Result<(Option<Value>, Doc), Refusal>, Failure> {
            let doc = self.files.read_doc(bot_id, &path)?;
            let after_hash = entry["afterHash"].as_str();
            let untouched = match after_hash {
                None => !doc.exists,
                Some(hash) => doc.exists && doc.hash == hash,
            };
            let before = entry["before"].as_str().unwrap_or("").to_owned();
            let mut text = before.clone();
            if !untouched {
                if entry["kind"] == "edited" && !doc.exists {
                    return Ok(Err(Refusal::keyed(UNDO_DELETED_LATER)));
                }
                let after = match after_hash {
                    None => Some(String::new()),
                    Some(hash) => std::iter::once(Some(doc.text.clone()))
                        .chain(std::iter::once(self.baseline(bot_id, &path)))
                        .chain(
                            rows.iter()
                                .filter(|row| row["path"] == path.as_str())
                                .map(|row| row["before"].as_str().map(str::to_owned)),
                        )
                        .flatten()
                        .find(|known| hash_text(known) == hash),
                };
                let Some(after) = after else {
                    return Ok(Err(Refusal::keyed(UNDO_INSEPARABLE)));
                };
                let merged = match undo_onto(&before, &after, &doc.text) {
                    Ok(merged) => merged,
                    Err(key) => return Ok(Err(Refusal::keyed(key))),
                };
                if merged == doc.text {
                    return Ok(Err(Refusal::keyed(UNDO_NOTHING_LEFT)));
                }
                text = merged;
            }
            if entry["kind"] == "created" && text.is_empty() && path != MEMORY_INDEX {
                let removed = self.delete(bot_id, &path, &by)?;
                let gone = Doc {
                    path: path.clone(),
                    text: String::new(),
                    hash: hash_text(""),
                    exists: false,
                };
                return Ok(Ok((removed, gone)));
            }
            let (doc, written) = self.write(bot_id, &path, &text, &by, Some(&doc.hash))?;
            Ok(Ok((written, doc)))
        })();
        match outcome {
            Err(Failure::Store(error)) => Ok(Err(Refusal::plain(error.status, &error.message))),
            other => other,
        }
    }
}

fn read_tail(file: &std::path::Path, keep: u64) -> io::Result<String> {
    let mut handle = fs::File::open(file)?;
    let size = handle.metadata()?.len();
    let offset = size.saturating_sub(keep);
    handle.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    handle.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_diff_has_context_and_counts() {
        let diff = unified_diff("a\nb\nc\n", "a\nB\nc\n", "MEMORY.md");
        assert_eq!(
            diff.text,
            "--- a/MEMORY.md\n+++ b/MEMORY.md\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c"
        );
        assert_eq!((diff.added, diff.removed), (1, 1));
    }

    #[test]
    fn undo_keeps_a_later_change_elsewhere_and_refuses_one_on_the_same_lines() {
        let before = "a\nb\nc\nd\ne\nf\n";
        let after = "a\nB\nc\nd\ne\nf\n";
        assert_eq!(
            undo_onto(before, after, "a\nB\nc\nd\ne\nF\n").unwrap(),
            "a\nb\nc\nd\ne\nF\n"
        );
        assert_eq!(
            undo_onto(before, after, "a\nBB\nc\nd\ne\nf\n"),
            Err(UNDO_CHANGED_AGAIN)
        );
    }
}
