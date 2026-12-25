//! SQLite opens read-only, never `immutable`: both databases run in WAL mode and recent rows live in the -wal file,
//! which immutable skips. Handles close after each short query so a scan never blocks the app's checkpoint.

use super::normalize::{HARNESS_NOTICE, is_tool_identifier, slice_units};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::Duration;

const MAX_TEXT: usize = 2_000;
/// A log never read before is read from at most this far from its end.
const FIRST_READ_BYTES: u64 = 8 * 1024 * 1024;

pub enum Record {
    Tool {
        id: String,
        thread_id: String,
        turn_id: Option<String>,
        bot_id: Option<String>,
        at: f64,
        tool: String,
        text: String,
    },
    Turn {
        id: String,
        thread_id: String,
        turn_id: Option<String>,
        bot_id: Option<String>,
        at: f64,
        ok: bool,
        stop_reason: Option<String>,
        cost: Option<f64>,
    },
    Queue {
        id: String,
        assignment_id: String,
        thread_id: Option<String>,
        bot_id: Option<String>,
        at: f64,
        wait_ms: f64,
        started: bool,
    },
}

fn with_read_only_db<T>(
    file: &Path,
    read: impl FnOnce(&Connection) -> rusqlite::Result<T>,
) -> rusqlite::Result<Option<T>> {
    if !file.exists() {
        return Ok(None);
    }
    let db = Connection::open_with_flags(
        file,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(2_000))?;
    read(&db).map(Some)
}

#[derive(Default)]
pub struct ThreadOwners {
    owners: HashMap<String, String>,
    names: Vec<String>,
}

pub fn read_thread_owners(data_dir: &Path) -> ThreadOwners {
    let mut who = ThreadOwners::default();
    let Ok(Value::Array(bots)) = crate::registry::read_part(data_dir, crate::registry::Part::Bots)
    else {
        return who;
    };
    for bot in &bots {
        let Some(id) = bot.get("id").and_then(Value::as_str) else {
            continue;
        };
        if let Some(name) = bot.get("name").and_then(Value::as_str)
            && !name.trim_matches(super::normalize::is_js_space).is_empty()
        {
            who.names.push(name.to_owned());
        }
        if let Some(thread) = bot.get("threadId").and_then(Value::as_str) {
            who.owners.insert(thread.to_owned(), id.to_owned());
        }
        for task in bot
            .get("tasks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(thread) = task.get("threadId").and_then(Value::as_str) {
                who.owners.insert(thread.to_owned(), id.to_owned());
            }
        }
    }
    who
}

fn sql_number(value: rusqlite::types::Value) -> f64 {
    match value {
        rusqlite::types::Value::Integer(n) => n as f64,
        rusqlite::types::Value::Real(n) => n,
        rusqlite::types::Value::Text(text) => text.trim().parse().unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

fn text_field<'a>(object: &'a Value, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str)
}

fn present(text: Option<&str>) -> Option<String> {
    text.filter(|text| !text.is_empty()).map(str::to_owned)
}

/// Activity rows are UPDATEd when a tool finishes, so this rereads an `at` window instead of keeping a rowid cursor.
pub fn read_tool_records(
    data_dir: &Path,
    since_at: f64,
    who: &ThreadOwners,
) -> rusqlite::Result<Vec<Record>> {
    let mut rows = with_read_only_db(&data_dir.join("messages.db"), |db| {
        let threads: Vec<String> = db
            .prepare("SELECT DISTINCT thread_id FROM messages")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut failed = db.prepare(
            "SELECT thread_id, id, at, json FROM messages
      WHERE thread_id = ? AND at >= ? AND kind = 'activity' AND json_extract(json, '$.tool.ok') = 0",
        )?;
        let mut rows = Vec::new();
        for thread in threads {
            let found = failed.query_map(rusqlite::params![thread, since_at], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    sql_number(row.get(2)?),
                    row.get::<_, String>(3)?,
                ))
            })?;
            for row in found {
                rows.push(row?);
            }
        }
        Ok(rows)
    })?
    .unwrap_or_default();
    rows.sort_by(|a, b| a.2.partial_cmp(&b.2).unwrap_or(std::cmp::Ordering::Equal));
    let mut records = Vec::new();
    for (thread_id, id, at, json) in rows {
        let Ok(message) = crate::json_input::from_str::<Value>(&json) else {
            continue;
        };
        let tool = message.get("tool").cloned().unwrap_or(Value::Null);
        let name = text_field(&tool, "name").unwrap_or("");
        let notice = !is_tool_identifier(name);
        let text = if notice {
            without_names(name, &who.names)
        } else {
            text_field(&tool, "output")
                .or_else(|| text_field(&tool, "summary"))
                .unwrap_or("")
                .to_owned()
        };
        let from = message.get("from").cloned().unwrap_or(Value::Null);
        let bot_id = text_field(&from, "botId")
            .map(str::to_owned)
            .or_else(|| who.owners.get(&thread_id).cloned());
        records.push(Record::Tool {
            id,
            at,
            tool: if notice {
                HARNESS_NOTICE.to_owned()
            } else {
                name.to_owned()
            },
            text: slice_units(&text, MAX_TEXT),
            turn_id: present(text_field(&message, "turnId")),
            bot_id: bot_id.filter(|id| !id.is_empty()),
            thread_id,
        });
    }
    Ok(records)
}

fn without_names(text: &str, names: &[String]) -> String {
    let mut sorted: Vec<&String> = names.iter().collect();
    // longest first, so "Editor 10" is not left as "<bot>0"
    sorted.sort_by_key(|name| std::cmp::Reverse(name.encode_utf16().count()));
    sorted.into_iter().fold(text.to_owned(), |out, name| {
        out.replace(name.as_str(), "<bot>")
    })
}

/// A log's read position; `hwm` is the newest createdAt already read, so a log rewritten through a rename is not read twice.
pub struct LogOffset {
    pub ino: f64,
    pub offset: f64,
    pub hwm: f64,
}

impl LogOffset {
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("ino".into(), super::store::number(self.ino));
        out.insert("offset".into(), super::store::number(self.offset));
        out.insert("hwm".into(), super::store::number(self.hwm));
        Value::Object(out)
    }
}

pub struct TurnRead {
    pub records: Vec<Record>,
    pub offsets: Vec<(String, LogOffset)>,
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

pub fn read_turn_records(
    data_dir: &Path,
    previous: &Map<String, Value>,
    who: &ThreadOwners,
) -> TurnRead {
    let dir = data_dir.join("events");
    let mut read = TurnRead {
        records: Vec::new(),
        offsets: Vec::new(),
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return read;
    };
    let mut files: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.ends_with(".ndjson"))
        .collect();
    files.sort();
    for name in files {
        let earlier = previous.get(&name).filter(|value| truthy(value));
        let Some(mut tail) = read_log_tail(&dir.join(&name), earlier) else {
            continue;
        };
        let file_thread = &name[..name.len() - ".ndjson".len()];
        for line in &tail.lines {
            if !line.contains("\"turn.completed\"") {
                continue;
            }
            let Ok(event) = crate::json_input::from_str::<Value>(line) else {
                continue;
            };
            if text_field(&event, "type") != Some("turn.completed") {
                continue;
            }
            let Some(event_id) = text_field(&event, "eventId") else {
                continue;
            };
            let Some(at) = text_field(&event, "createdAt").and_then(parse_date) else {
                continue;
            };
            if at <= tail.skip_through {
                continue;
            }
            tail.offset.hwm = tail.offset.hwm.max(at);
            let thread = text_field(&event, "threadId")
                .unwrap_or(file_thread)
                .to_owned();
            read.records.push(Record::Turn {
                id: event_id.to_owned(),
                at,
                ok: event.get("ok") != Some(&Value::Bool(false)),
                stop_reason: text_field(&event, "stopReason").map(str::to_owned),
                cost: event
                    .get("cost")
                    .and_then(Value::as_f64)
                    .filter(|cost| cost.is_finite()),
                turn_id: present(text_field(&event, "turnId")),
                bot_id: who.owners.get(&thread).cloned().filter(|id| !id.is_empty()),
                thread_id: thread,
            });
        }
        read.offsets.push((name, tail.offset));
    }
    read
}

/// `Date.parse` of the ISO time `toISOString` writes.
fn parse_date(text: &str) -> Option<f64> {
    let stamp: jiff::Timestamp = text.parse().ok()?;
    Some(stamp.as_millisecond() as f64)
}

pub struct LogTail {
    pub lines: Vec<String>,
    pub offset: LogOffset,
    pub skip_through: f64,
}

fn field(value: Option<&Value>, key: &str) -> Option<f64> {
    value?.get(key)?.as_f64()
}

/// From the start when the file was replaced or truncated; None when it cannot be read.
pub fn read_log_tail(file: &Path, previous: Option<&Value>) -> Option<LogTail> {
    let mut handle = File::open(file).ok()?;
    let meta = std::fs::metadata(file).ok()?;
    let (size, ino) = (meta.len(), meta.ino() as f64);
    let continues = previous.is_some()
        && field(previous, "ino") == Some(ino)
        && field(previous, "offset").is_some_and(|offset| offset <= size as f64);
    let start = if continues {
        field(previous, "offset").unwrap_or(0.0) as u64
    } else if previous.is_some() {
        0
    } else {
        size.saturating_sub(FIRST_READ_BYTES)
    };
    // a rewritten file starts over at 0; its kept tail was read before
    let skip_through = if continues {
        f64::NEG_INFINITY
    } else {
        field(previous, "hwm").unwrap_or(f64::NEG_INFINITY)
    };
    let mut offset = LogOffset {
        ino,
        offset: start as f64,
        hwm: field(previous, "hwm").unwrap_or(0.0),
    };
    if size == start {
        return Some(LogTail {
            lines: Vec::new(),
            offset,
            skip_through,
        });
    }
    let mut buffer = Vec::new();
    let read = handle
        .seek(SeekFrom::Start(start))
        .and_then(|_| (&mut handle).take(size - start).read_to_end(&mut buffer));
    if read.is_err() {
        return None;
    }
    // only whole lines: a half-written record is read next time
    let Some(end) = buffer.iter().rposition(|&b| b == b'\n') else {
        return Some(LogTail {
            lines: Vec::new(),
            offset,
            skip_through,
        });
    };
    let mut text = String::from_utf8_lossy(&buffer[..=end]).into_owned();
    // a first read that began mid-file drops its partial first line
    if previous.is_none() && start > 0 {
        text = text[text.find('\n').map_or(0, |at| at + 1)..].to_owned();
    }
    offset.offset = (start + end as u64 + 1) as f64;
    let lines = text
        .split('\n')
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    Some(LogTail {
        lines,
        offset,
        skip_through,
    })
}

struct Wait {
    eid: f64,
    aid: String,
    at: f64,
    kind: String,
    status: Option<String>,
    bot: Option<String>,
    thread: Option<String>,
}

/// A wait runs from `enqueued` or `resume_due` to the next `started`; one not started yet reports the time so far.
pub fn read_queue_records(
    data_dir: &Path,
    since_at: f64,
    now: f64,
    who: &ThreadOwners,
) -> rusqlite::Result<Vec<Record>> {
    let rows = with_read_only_db(&data_dir.join("runtime.db"), |db| {
        let mut query = db.prepare(
            "
    SELECT e.id AS eid, e.assignment_id AS aid, e.at, e.kind, a.status, a.assignee_bot_id AS bot, a.assignee_thread_id AS thread
    FROM assignment_events e JOIN assignments a ON a.id = e.assignment_id
    WHERE e.kind IN ('enqueued', 'resume_due', 'started')
      AND (a.status IN ('queued', 'resume') OR e.assignment_id IN (SELECT assignment_id FROM assignment_events WHERE at >= ?))
    ORDER BY e.assignment_id, e.id",
        )?;
        let rows = query.query_map([since_at], |row| {
            Ok(Wait {
                eid: sql_number(row.get(0)?),
                aid: row.get(1)?,
                at: sql_number(row.get(2)?),
                kind: row.get(3)?,
                status: row.get(4)?,
                bot: row.get(5)?,
                thread: row.get(6)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    })?
    .unwrap_or_default();
    let mut records = Vec::new();
    let waits = |wait: &Wait| matches!(wait.status.as_deref(), Some("queued" | "resume"));
    let mut waiting: Option<&Wait> = None;
    for row in &rows {
        if let Some(wait) = waiting.filter(|wait| wait.aid != row.aid) {
            if waits(wait) {
                records.push(queue_record(wait, now, false, who));
            }
            waiting = None;
        }
        if row.kind != "started" {
            waiting = Some(row);
        } else {
            if let Some(wait) = waiting
                && row.at >= since_at
            {
                records.push(queue_record(wait, row.at, true, who));
            }
            waiting = None;
        }
    }
    if let Some(wait) = waiting.filter(|wait| waits(wait)) {
        records.push(queue_record(wait, now, false, who));
    }
    Ok(records)
}

fn queue_record(wait: &Wait, end: f64, started: bool, who: &ThreadOwners) -> Record {
    let bot_id = wait
        .bot
        .clone()
        .filter(|bot| !bot.is_empty())
        .or_else(|| {
            wait.thread
                .as_ref()
                .and_then(|thread| who.owners.get(thread).cloned())
        })
        .filter(|bot| !bot.is_empty());
    Record::Queue {
        id: format!("{}:{}", wait.aid, super::store::js_text(wait.eid)),
        assignment_id: wait.aid.clone(),
        thread_id: wait.thread.clone(),
        bot_id,
        at: end,
        wait_ms: (end - wait.at).max(0.0),
        started,
    }
}

pub fn io_error(error: rusqlite::Error) -> io::Error {
    io::Error::other(error)
}
