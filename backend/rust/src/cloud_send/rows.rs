//! A conversation's stored rows as a move reads them from `messages.db`: its links, its newest row, and a page after a point.

use super::merge::Held;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io;

pub const PAGE_ROWS: usize = 300;
/// A page's rows past its first, by stored size.
pub const PAGE_BYTES: usize = 2 * 1024 * 1024;
/// What one page may hold in memory once it must reach past its first rows.
const READ_CAP: usize = 64 * 1024 * 1024;

fn sql<T>(result: rusqlite::Result<T>) -> io::Result<T> {
    result.map_err(io::Error::other)
}

/// A conversation's rows, oldest first, each with its parent, and its active leaf.
pub struct Links {
    pub ids: Vec<String>,
    pub parent: HashMap<String, Option<String>>,
    pub leaf: Option<String>,
}

impl Links {
    /// The ids on the path from the root to the leaf.
    pub fn path(&self) -> Vec<String> {
        let mut path = Vec::new();
        let mut seen = HashSet::new();
        let mut at = self.leaf.as_deref();
        while let Some(id) = at
            && self.parent.contains_key(id)
            && seen.insert(id)
        {
            path.push(id.to_owned());
            at = self.parent[id].as_deref();
        }
        path.reverse();
        path
    }
}

/// Null when `messages.db` holds no row of it. A row stored without a parent follows the row before it.
pub fn links(db: &Connection, thread: &str) -> io::Result<Option<Links>> {
    let mut query = sql(db.prepare_cached(
        "SELECT id, json_type(json, '$.parentId') IS NULL,
                CASE json_type(json, '$.parentId') WHEN 'text' THEN json_extract(json, '$.parentId') END
         FROM messages WHERE thread_id = ?1 ORDER BY rowid",
    ))?;
    let mut rows = sql(query.query([thread]))?;
    let (mut ids, mut parent) = (Vec::new(), HashMap::new());
    let mut previous: Option<String> = None;
    while let Some(row) = sql(rows.next())? {
        let id: String = sql(row.get(0))?;
        let absent: bool = sql(row.get(1))?;
        let own: Option<String> = sql(row.get(2))?;
        parent.insert(id.clone(), if absent { previous.clone() } else { own });
        previous = Some(id.clone());
        ids.push(id);
    }
    if ids.is_empty() {
        return Ok(None);
    }
    let leaf = leaf(db, thread, ids.last())?;
    Ok(Some(Links { ids, parent, leaf }))
}

fn leaf(db: &Connection, thread: &str, last: Option<&String>) -> io::Result<Option<String>> {
    let kept: Option<String> = sql(db
        .query_row(
            "SELECT active_leaf_id FROM thread_state WHERE thread_id = ?1",
            [thread],
            |row| row.get(0),
        )
        .optional())?
    .flatten();
    Ok(kept
        .filter(|leaf| !leaf.is_empty())
        .or_else(|| last.cloned()))
}

/// A conversation's rows as a merge reads them, oldest first, and its active leaf.
pub fn held(db: &Connection, thread: &str) -> io::Result<(Vec<Held>, Option<String>)> {
    let mut query = sql(db.prepare_cached(
        "SELECT id, at, role, json_type(json, '$.parentId') IS NULL,
                CASE json_type(json, '$.parentId') WHEN 'text' THEN json_extract(json, '$.parentId') END
         FROM messages WHERE thread_id = ?1 ORDER BY rowid",
    ))?;
    let mut rows = sql(query.query([thread]))?;
    let mut out: Vec<Held> = Vec::new();
    while let Some(row) = sql(rows.next())? {
        let absent: bool = sql(row.get(3))?;
        let own: Option<String> = sql(row.get(4))?;
        out.push(Held {
            id: sql(row.get(0))?,
            at: sql(row.get::<_, Option<f64>>(1))?.unwrap_or(f64::NAN),
            role: sql(row.get::<_, Option<String>>(2))?.unwrap_or_default(),
            parent: if absent {
                out.last().map(|previous| previous.id.clone())
            } else {
                own
            },
        });
    }
    let leaf = leaf(db, thread, out.last().map(|row| &row.id))?;
    Ok((out, leaf))
}

pub fn no_links() -> Links {
    Links {
        ids: Vec::new(),
        parent: HashMap::new(),
        leaf: None,
    }
}

/// The newest stored row of a conversation: its row number and id.
pub fn head(db: &Connection, thread: &str) -> io::Result<Option<(i64, String)>> {
    sql(db
        .query_row(
            "SELECT rowid, id FROM messages WHERE thread_id = ?1 ORDER BY rowid DESC LIMIT 1",
            [thread],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional())
}

/// The stored rows of a conversation with these ids; `owners`: only those a person wrote or that carry a card.
pub fn stored(
    db: &Connection,
    thread: &str,
    ids: &[String],
    owners: bool,
) -> io::Result<Vec<Value>> {
    let filter = if owners {
        " AND (role = 'user' OR instr(json, '\"card\"') > 0)"
    } else {
        ""
    };
    let mut query = sql(db.prepare_cached(&format!(
        "SELECT json FROM messages WHERE thread_id = ?1 AND id = ?2{filter}"
    )))?;
    let mut out = Vec::new();
    for id in ids {
        for json in sql(query.query_map(params![thread, id], |row| row.get::<_, String>(0)))? {
            out.push(serde_json::from_str(&sql(json)?)?);
        }
    }
    Ok(out)
}

/// Each stored row naming an attachment, in row order.
pub fn naming_attachments(db: &Connection, thread: &str) -> io::Result<Vec<Value>> {
    let mut query = sql(db.prepare_cached(
        "SELECT json FROM messages WHERE thread_id = ?1 AND (instr(json, 'attachments') > 0 OR instr(json, '<attached-') > 0) ORDER BY rowid",
    ))?;
    let mut out = Vec::new();
    for json in sql(query.query_map([thread], |row| row.get::<_, String>(0)))? {
        out.push(serde_json::from_str(&sql(json)?)?);
    }
    Ok(out)
}

struct Row {
    at: i64,
    json: Option<String>,
}

pub struct Page {
    pub rows: Vec<Value>,
    pub leaf: Option<String>,
    pub last: i64,
    pub last_id: Option<String>,
    pub more: bool,
    pub restarted: bool,
}

fn numbers(db: &Connection, thread: &str) -> io::Result<Vec<(String, i64)>> {
    let mut query = sql(db.prepare_cached("SELECT id, rowid FROM messages WHERE thread_id = ?1"))?;
    sql(query.query_map([thread], |row| Ok((row.get(0)?, row.get(1)?))))?
        .map(sql)
        .collect()
}

fn size(raw: i64) -> usize {
    usize::try_from(raw).unwrap_or(0)
}

/// Rows numbered past `after` up to and including `through`, whole.
fn through(db: &Connection, thread: &str, after: i64, upto: i64) -> io::Result<Vec<Row>> {
    let mut query = sql(db.prepare_cached(
        "SELECT rowid, length(CAST(json AS BLOB)), json FROM messages WHERE thread_id = ?1 AND rowid > ?2 AND rowid <= ?3 ORDER BY rowid",
    ))?;
    let mut rows = sql(query.query(params![thread, after, upto]))?;
    let (mut out, mut held) = (Vec::new(), 0usize);
    while let Some(row) = sql(rows.next())? {
        held += size(sql(row.get(1))?);
        if held > READ_CAP {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "page too large",
            ));
        }
        out.push(Row {
            at: sql(row.get(0))?,
            json: Some(sql(row.get(2))?),
        });
    }
    Ok(out)
}

/// A conversation's rows stored after `after`, oldest first. `after` counts only while its row is still `after_id`: a deleted
/// row's number can be given out again, so otherwise the conversation starts over (`restarted`). A page never ends between a
/// row of the active `path` and a row above it on it, which an inserted row can be stored after; `leaf` is the deepest row of
/// the path whose rows up from the root all are at or before the page's end.
pub fn page(
    db: &Connection,
    thread: &str,
    after: i64,
    after_id: Option<&str>,
    path: &[String],
) -> io::Result<Page> {
    let numbers = numbers(db, thread)?;
    let by_id: HashMap<&str, i64> = numbers.iter().map(|(id, at)| (id.as_str(), *at)).collect();
    let held = after > 0 && after_id.is_some_and(|id| by_id.get(id) == Some(&after));
    let from = if held { after } else { 0 };
    let mut found = {
        let mut query = sql(db.prepare_cached(
            "SELECT rowid, length(CAST(json AS BLOB)), json FROM messages WHERE thread_id = ?1 AND rowid > ?2 ORDER BY rowid LIMIT ?3",
        ))?;
        let mut rows = sql(query.query(params![thread, from, PAGE_ROWS as i64 + 1]))?;
        let (mut out, mut bytes, mut open) = (Vec::new(), 0usize, true);
        while let Some(row) = sql(rows.next())? {
            let own = size(sql(row.get(1))?);
            open = open && out.len() < PAGE_ROWS && (out.is_empty() || bytes + own <= PAGE_BYTES);
            let json = if open {
                Some(sql(row.get::<_, String>(2))?)
            } else {
                None
            };
            if open {
                bytes += own;
            }
            out.push(Row {
                at: sql(row.get(0))?,
                json,
            });
        }
        out
    };
    let kept = found.iter().take_while(|row| row.json.is_some()).count();
    let mut on_path: Vec<(&str, i64, i64)> = Vec::new();
    for id in path {
        let Some(&at) = by_id.get(id.as_str()) else {
            break;
        };
        let highest = at.max(on_path.last().map_or(0, |row| row.2));
        on_path.push((id, at, highest));
    }
    let highest: HashMap<i64, i64> = on_path.iter().map(|row| (row.1, row.2)).collect();
    let reach = |rows: &[Row]| {
        rows.iter().fold(0, |most, row| {
            most.max(highest.get(&row.at).copied().unwrap_or(0))
        })
    };
    let mut count = kept;
    while count > 0 && reach(&found[..count]) > found[count - 1].at {
        count -= 1;
    }
    if count == 0 && kept > 0 {
        let mut end = reach(&found[..1]);
        loop {
            found = through(db, thread, from, end)?;
            let reached = reach(&found);
            if reached > end {
                end = reached;
                continue;
            }
            count = found.len();
            let next: Option<i64> = sql(db
                .query_row(
                    "SELECT rowid FROM messages WHERE thread_id = ?1 AND rowid > ?2 ORDER BY rowid LIMIT 1",
                    params![thread, end],
                    |row| row.get(0),
                )
                .optional())?;
            found.extend(next.map(|at| Row { at, json: None }));
            break;
        }
    }
    let more = found.len() > count;
    found.truncate(count);
    let mut previous = None;
    let mut previous_at = 0;
    if from > 0 {
        for (id, at) in &numbers {
            if *at <= from && *at > previous_at {
                previous = Some(id.clone());
                previous_at = *at;
            }
        }
    }
    let end = found.last().map_or(from, |row| row.at);
    let mut rows = Vec::with_capacity(found.len());
    for row in &found {
        let mut message: Value = serde_json::from_str(row.json.as_deref().unwrap_or("null"))?;
        if let Some(fields) = message.as_object_mut()
            && !fields.contains_key("parentId")
        {
            fields.insert(
                "parentId".into(),
                previous.clone().map_or(Value::Null, Value::String),
            );
        }
        previous = message["id"].as_str().map(str::to_owned);
        rows.push(message);
    }
    let leaf = on_path
        .iter()
        .take_while(|row| row.2 <= end)
        .last()
        .map(|row| row.0.to_owned());
    let last_id = rows
        .last()
        .and_then(|row| row["id"].as_str().map(str::to_owned))
        .or_else(|| {
            if held {
                after_id.map(str::to_owned)
            } else {
                None
            }
        });
    Ok(Page {
        rows,
        leaf,
        last: end,
        last_id,
        more,
        restarted: after > 0 && !held,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database(rows: &[(&str, &str, &str)]) -> Connection {
        let db = Connection::open_in_memory().expect("memory database");
        db.execute_batch(
            "CREATE TABLE messages (thread_id TEXT NOT NULL, id TEXT NOT NULL, at INTEGER, role TEXT, kind TEXT, text TEXT, json TEXT NOT NULL);
             CREATE TABLE thread_state (thread_id TEXT PRIMARY KEY, active_leaf_id TEXT);",
        )
        .expect("schema");
        for (thread, id, json) in rows {
            db.execute(
                "INSERT INTO messages (thread_id, id, json) VALUES (?1, ?2, ?3)",
                params![thread, id, json],
            )
            .expect("row");
        }
        db
    }

    #[test]
    fn a_row_without_a_parent_follows_the_row_before_it() {
        let db = database(&[
            ("t", "a", r#"{"id":"a"}"#),
            ("t", "b", r#"{"id":"b"}"#),
            ("t", "c", r#"{"id":"c","parentId":"a"}"#),
        ]);
        let links = links(&db, "t").expect("read").expect("rows");
        assert_eq!(links.parent["b"].as_deref(), Some("a"));
        assert_eq!(links.path(), ["a", "c"]);
        assert!(super::links(&db, "other").expect("read").is_none());
    }

    #[test]
    fn a_page_goes_whole_rows_oldest_first_and_restarts_when_its_cursor_row_is_gone() {
        let db = database(&[("t", "a", r#"{"id":"a"}"#), ("t", "b", r#"{"id":"b"}"#)]);
        let first = page(&db, "t", 0, None, &[]).expect("page");
        assert_eq!(
            (first.rows.len(), first.last, first.more, first.restarted),
            (2, 2, false, false)
        );
        assert_eq!(first.rows[1]["parentId"], "a");
        let again = page(&db, "t", 2, Some("b"), &[]).expect("page");
        assert!(again.rows.is_empty() && !again.restarted && again.last_id.as_deref() == Some("b"));
        let moved = page(&db, "t", 2, Some("zz"), &[]).expect("page");
        assert!(moved.restarted && moved.rows.len() == 2);
    }

    #[test]
    fn a_page_never_ends_before_a_row_the_active_path_reaches_ahead_to() {
        let rows: Vec<String> = (1..=4).map(|n| format!(r#"{{"id":"r{n}"}}"#)).collect();
        let db = database(&[
            ("t", "r1", &rows[0]),
            ("t", "r2", &rows[1]),
            ("t", "r3", &rows[2]),
            ("t", "r4", &rows[3]),
        ]);
        let path: Vec<String> = ["r3", "r1"].map(str::to_owned).to_vec();
        let found = page(&db, "t", 0, None, &path).expect("page");
        assert_eq!(found.rows.len(), 4);
        assert_eq!(found.leaf.as_deref(), Some("r1"));
    }
}
