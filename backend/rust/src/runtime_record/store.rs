use super::schema::{self, Rec};
use rusqlite::{Connection, OpenFlags, params, params_from_iter, types::Value as Sql};
use serde_json::Value;
use std::cell::Cell;
use std::io;
use std::path::Path;

const TERMINAL: &str = "'completed', 'failed', 'cancelled'";

fn schema_sql() -> String {
    format!(
        "CREATE TABLE IF NOT EXISTS assignments (
           id TEXT PRIMARY KEY, root_id TEXT NOT NULL, parent_id TEXT, status TEXT NOT NULL,
           requester_thread_id TEXT, requester_run_id TEXT, assignee_bot_id TEXT NOT NULL,
           assignee_thread_id TEXT NOT NULL, created_at INTEGER NOT NULL, finished_at INTEGER, json TEXT NOT NULL);
         CREATE INDEX IF NOT EXISTS assignments_root ON assignments(root_id);
         CREATE INDEX IF NOT EXISTS assignments_parent ON assignments(parent_id);
         CREATE INDEX IF NOT EXISTS assignments_status ON assignments(status);
         CREATE INDEX IF NOT EXISTS assignments_requester_thread ON assignments(requester_thread_id);
         CREATE INDEX IF NOT EXISTS assignments_requester_run ON assignments(requester_run_id);
         CREATE INDEX IF NOT EXISTS assignments_assignee ON assignments(assignee_bot_id, assignee_thread_id);
         CREATE INDEX IF NOT EXISTS assignments_assignee_thread ON assignments(assignee_thread_id, created_at);
         CREATE INDEX IF NOT EXISTS assignments_live ON assignments(created_at) WHERE status NOT IN ({TERMINAL});
         CREATE TABLE IF NOT EXISTS assignment_events (
           id INTEGER PRIMARY KEY AUTOINCREMENT, assignment_id TEXT NOT NULL, at INTEGER NOT NULL,
           kind TEXT NOT NULL, detail TEXT);
         CREATE INDEX IF NOT EXISTS assignment_events_assignment ON assignment_events(assignment_id, id);
         CREATE TABLE IF NOT EXISTS inbox (
           id TEXT PRIMARY KEY, owner_bot_id TEXT, owner_thread_id TEXT, owner_run_id TEXT,
           assignment_id TEXT NOT NULL, kind TEXT NOT NULL, created_at INTEGER NOT NULL, delivered_at INTEGER);
         CREATE INDEX IF NOT EXISTS inbox_thread ON inbox(owner_thread_id, delivered_at);
         CREATE INDEX IF NOT EXISTS inbox_run ON inbox(owner_run_id, delivered_at);
         CREATE INDEX IF NOT EXISTS inbox_assignment ON inbox(assignment_id);"
    )
}

const ASSIGNMENT_COLUMNS: [&str; 11] = [
    "id",
    "root_id",
    "parent_id",
    "status",
    "requester_thread_id",
    "requester_run_id",
    "assignee_bot_id",
    "assignee_thread_id",
    "created_at",
    "finished_at",
    "json",
];

pub struct Event<'a> {
    pub kind: &'a str,
    pub detail: Option<String>,
    pub at: u64,
}

#[derive(Debug, PartialEq)]
pub struct EventRow {
    pub id: i64,
    pub assignment_id: String,
    pub at: i64,
    pub kind: String,
    pub detail: Option<String>,
}

#[derive(Debug, PartialEq)]
pub struct InboxRow {
    pub id: String,
    pub owner_bot_id: Option<String>,
    pub owner_thread_id: Option<String>,
    pub owner_run_id: Option<String>,
    pub assignment_id: String,
    pub kind: String,
    pub created_at: i64,
    pub delivered_at: Option<i64>,
}

impl InboxRow {
    /// The item as pinned Node reads it back: camelCase, what is not set left out.
    pub fn json(&self) -> Value {
        let mut item = serde_json::Map::new();
        item.insert("id".into(), self.id.clone().into());
        for (key, value) in [
            ("ownerBotId", &self.owner_bot_id),
            ("ownerThreadId", &self.owner_thread_id),
            ("ownerRunId", &self.owner_run_id),
        ] {
            if let Some(value) = value {
                item.insert(key.into(), value.clone().into());
            }
        }
        item.insert("assignmentId".into(), self.assignment_id.clone().into());
        item.insert("kind".into(), self.kind.clone().into());
        item.insert("createdAt".into(), self.created_at.into());
        if let Some(at) = self.delivered_at {
            item.insert("deliveredAt".into(), at.into());
        }
        Value::Object(item)
    }
}

#[derive(Default)]
pub struct Owner {
    pub bot_id: Option<String>,
    pub thread_id: Option<String>,
    pub run_id: Option<String>,
}

#[derive(Default)]
pub struct Filter {
    pub root_id: Option<String>,
    pub non_terminal: bool,
    pub owner_thread_id: Option<String>,
    pub assignee: Option<(String, String)>,
    pub assignee_thread_id: Option<String>,
    pub roots: bool,
    pub open_since: Option<u64>,
}

pub struct Store {
    db: Connection,
    depth: Cell<u32>,
}

fn sql<T>(value: rusqlite::Result<T>) -> io::Result<T> {
    value.map_err(io::Error::other)
}

fn txt(value: &str) -> Sql {
    Sql::Text(value.to_owned())
}

fn text(row: &rusqlite::Row<'_>, at: usize) -> rusqlite::Result<String> {
    row.get(at)
}

impl Store {
    /// Opens the folder's `runtime.db` as Node does, refusing a file another version of the schema made.
    pub fn open(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(path)?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        let db = sql(Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        ))?;
        sql(db.busy_timeout(std::time::Duration::from_millis(5000)))?;
        sql(db.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;
             PRAGMA journal_size_limit = 67108864; PRAGMA temp_store = MEMORY;",
        ))?;
        Self::ready(db)
    }

    pub fn open_memory() -> io::Result<Self> {
        Self::ready(sql(Connection::open_in_memory())?)
    }

    fn ready(db: Connection) -> io::Result<Self> {
        let version: i64 = sql(db.query_row("PRAGMA user_version", [], |row| row.get(0)))?;
        if version != 0 {
            return Err(io::Error::other(format!(
                "runtime.db is of version {version}, which this build does not know"
            )));
        }
        sql(db.execute_batch(&schema_sql()))?;
        let columns: Vec<String> = {
            let mut table = sql(db.prepare("SELECT name FROM pragma_table_info('assignments')"))?;
            sql(sql(table.query_map([], |row| row.get(0)))?.collect())?
        };
        if columns != ASSIGNMENT_COLUMNS {
            return Err(io::Error::other(
                "runtime.db holds an assignments table this build does not know",
            ));
        }
        Ok(Self {
            db,
            depth: Cell::new(0),
        })
    }

    /// Nested calls join the outer transaction as a savepoint, as Node's do.
    pub fn transaction<T>(&self, act: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        let depth = self.depth.get();
        if depth > 0 {
            let name = format!("runtime_{depth}");
            sql(self.db.execute_batch(&format!("SAVEPOINT {name}")))?;
            self.depth.set(depth + 1);
            let done = act();
            self.depth.set(depth);
            if done.is_ok() {
                sql(self.db.execute_batch(&format!("RELEASE {name}")))?;
            } else {
                sql(self
                    .db
                    .execute_batch(&format!("ROLLBACK TO {name}; RELEASE {name}")))?;
            }
            return done;
        }
        sql(self.db.execute_batch("BEGIN IMMEDIATE"))?;
        self.depth.set(1);
        let done = act().and_then(|value| {
            sql(self.db.execute_batch("COMMIT"))?;
            Ok(value)
        });
        self.depth.set(0);
        if done.is_err() {
            let _ = self.db.execute_batch("ROLLBACK");
        }
        done
    }

    fn rows(&self, query: &str, args: Vec<Sql>) -> io::Result<Vec<Rec>> {
        let mut statement = sql(self.db.prepare_cached(query))?;
        let found: Vec<(String, String)> = sql(sql(statement
            .query_map(params_from_iter(args), |row| {
                Ok((text(row, 0)?, text(row, 1)?))
            }))?
        .collect())?;
        found
            .into_iter()
            .map(|(id, json)| schema::read(&json, &id).map_err(io::Error::other))
            .collect()
    }

    pub fn get(&self, id: &str) -> io::Result<Option<Rec>> {
        Ok(self
            .rows(
                "SELECT id, json FROM assignments WHERE id = ?",
                vec![txt(id)],
            )?
            .pop())
    }

    /// Direct children, `createdAt` order.
    pub fn children(&self, id: &str) -> io::Result<Vec<Rec>> {
        self.rows(
            "SELECT id, json FROM assignments WHERE parent_id = ? ORDER BY created_at, rowid",
            vec![txt(id)],
        )
    }

    pub fn all(&self, filter: &Filter) -> io::Result<Vec<Rec>> {
        let mut clauses: Vec<&str> = Vec::new();
        let mut args: Vec<Sql> = Vec::new();
        if let Some(root) = &filter.root_id {
            clauses.push("root_id = ?");
            args.push(txt(root));
        }
        if filter.non_terminal {
            clauses.push("status NOT IN ('completed', 'failed', 'cancelled')");
        }
        if let Some(thread) = &filter.owner_thread_id {
            clauses.push("requester_thread_id = ?");
            args.push(txt(thread));
        }
        if let Some((bot, thread)) = &filter.assignee {
            clauses.push("assignee_bot_id = ? AND assignee_thread_id = ?");
            args.push(txt(bot));
            args.push(txt(thread));
        }
        if let Some(thread) = &filter.assignee_thread_id {
            clauses.push("assignee_thread_id = ?");
            args.push(txt(thread));
        }
        if filter.roots {
            clauses.push("parent_id IS NULL");
        }
        if let Some(since) = filter.open_since {
            clauses.push("(finished_at IS NULL OR finished_at >= ?)");
            args.push(Sql::Integer(since as i64));
        }
        let wher = if clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", clauses.join(" AND "))
        };
        self.rows(
            &format!("SELECT id, json FROM assignments{wher} ORDER BY created_at, rowid"),
            args,
        )
    }

    fn columns(a: &Rec) -> io::Result<Vec<Sql>> {
        let word = |value: &Value| value.as_str().map(|text| Sql::Text(text.to_owned()));
        let at = |value: Option<&Value>| value.and_then(Value::as_i64).map(Sql::Integer);
        let inner = |outer: &str, key: &str| a.get(outer).and_then(|o| o.get(key));
        let missing = || io::Error::other("an assignment lacks a field the table keeps");
        Ok(vec![
            word(a.get("rootId").ok_or_else(missing)?).ok_or_else(missing)?,
            a.get("parentId").and_then(word).unwrap_or(Sql::Null),
            word(a.get("status").ok_or_else(missing)?).ok_or_else(missing)?,
            inner("requester", "threadId")
                .and_then(word)
                .unwrap_or(Sql::Null),
            inner("requester", "runId")
                .and_then(word)
                .unwrap_or(Sql::Null),
            inner("assignee", "botId")
                .and_then(word)
                .ok_or_else(missing)?,
            a.get("assignee")
                .and_then(|o| o.get("destination"))
                .and_then(|o| o.get("threadId"))
                .and_then(word)
                .ok_or_else(missing)?,
            at(a.get("createdAt")).ok_or_else(missing)?,
            at(a.get("finishedAt")).unwrap_or(Sql::Null),
            Sql::Text(serde_json::to_string(a)?),
        ])
    }

    fn write_event(&self, id: &str, event: &Event<'_>) -> io::Result<()> {
        sql(self.db.execute(
            "INSERT INTO assignment_events (assignment_id, at, kind, detail) VALUES (?, ?, ?, ?)",
            params![id, event.at as i64, event.kind, event.detail],
        ))?;
        Ok(())
    }

    pub fn insert(&self, a: &Rec, event: &Event<'_>) -> io::Result<()> {
        let id = a["id"].as_str().unwrap_or_default().to_owned();
        self.transaction(|| {
            let mut args = vec![Sql::Text(id.clone())];
            args.extend(Self::columns(a)?);
            sql(self.db.execute(
                "INSERT INTO assignments (id, root_id, parent_id, status, requester_thread_id, requester_run_id,
                 assignee_bot_id, assignee_thread_id, created_at, finished_at, json) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params_from_iter(args),
            ))?;
            self.write_event(&id, event)
        })
    }

    pub fn update(&self, a: &Rec, event: Option<&Event<'_>>) -> io::Result<()> {
        let id = a["id"].as_str().unwrap_or_default().to_owned();
        self.transaction(|| {
            let mut args = Self::columns(a)?;
            args.push(Sql::Text(id.clone()));
            let changes = sql(self.db.execute(
                "UPDATE assignments SET root_id = ?, parent_id = ?, status = ?, requester_thread_id = ?,
                 requester_run_id = ?, assignee_bot_id = ?, assignee_thread_id = ?, created_at = ?, finished_at = ?, json = ? WHERE id = ?",
                params_from_iter(args),
            ))?;
            if changes == 0 {
                return Err(io::Error::other(format!(
                    "runtime.db: assignment {id} does not exist"
                )));
            }
            event.map_or(Ok(()), |event| self.write_event(&id, event))
        })
    }

    /// Oldest first.
    pub fn events(&self, id: &str) -> io::Result<Vec<EventRow>> {
        let mut statement = sql(self.db.prepare_cached(
            "SELECT id, assignment_id, at, kind, detail FROM assignment_events WHERE assignment_id = ? ORDER BY id",
        ))?;
        sql(sql(statement.query_map([id], |row| {
            Ok(EventRow {
                id: row.get(0)?,
                assignment_id: row.get(1)?,
                at: row.get(2)?,
                kind: row.get(3)?,
                detail: row.get(4)?,
            })
        }))?
        .collect())
    }

    pub fn add_inbox(&self, item: &InboxRow) -> io::Result<()> {
        sql(self.db.execute(
            "INSERT INTO inbox (id, owner_bot_id, owner_thread_id, owner_run_id, assignment_id, kind, created_at, delivered_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                item.id,
                item.owner_bot_id,
                item.owner_thread_id,
                item.owner_run_id,
                item.assignment_id,
                item.kind,
                item.created_at,
                item.delivered_at
            ],
        ))?;
        Ok(())
    }

    pub fn mark_delivered(&self, ids: &[String], at: u64) -> io::Result<()> {
        for id in ids {
            sql(self.db.execute(
                "UPDATE inbox SET delivered_at = ? WHERE id = ? AND delivered_at IS NULL",
                params![at, id],
            ))?;
        }
        Ok(())
    }

    pub fn inbox(&self, owner: &Owner, undelivered_only: bool) -> io::Result<Vec<InboxRow>> {
        let mut clauses: Vec<&str> = Vec::new();
        let mut args: Vec<Sql> = Vec::new();
        for (clause, value) in [
            ("owner_bot_id = ?", &owner.bot_id),
            ("owner_thread_id = ?", &owner.thread_id),
            ("owner_run_id = ?", &owner.run_id),
        ] {
            if let Some(value) = value {
                clauses.push(clause);
                args.push(txt(value));
            }
        }
        if clauses.is_empty() {
            return Ok(Vec::new());
        }
        if undelivered_only {
            clauses.push("delivered_at IS NULL");
        }
        let mut statement = sql(self.db.prepare(&format!(
            "SELECT id, owner_bot_id, owner_thread_id, owner_run_id, assignment_id, kind, created_at, delivered_at
             FROM inbox WHERE {} ORDER BY created_at, rowid",
            clauses.join(" AND ")
        )))?;
        sql(sql(statement.query_map(params_from_iter(args), |row| {
            Ok(InboxRow {
                id: row.get(0)?,
                owner_bot_id: row.get(1)?,
                owner_thread_id: row.get(2)?,
                owner_run_id: row.get(3)?,
                assignment_id: row.get(4)?,
                kind: row.get(5)?,
                created_at: row.get(6)?,
                delivered_at: row.get(7)?,
            })
        }))?
        .collect())
    }
}
