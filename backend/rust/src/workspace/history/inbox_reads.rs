use super::{History, active_leaf, sql};
use crate::workspace::inbox::{InboxMessages, OpenCard, Thread, ToolCard};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, Transaction, TransactionBehavior};
use serde_json::{Number, Value};
use std::io;

const OPEN_CARDS: &str = "SELECT thread_id, id, at, json_extract(json, '$.card'),
        json_extract(json, '$.from.botId'), json_extract(json, '$.automation.copyOf')
      FROM messages WHERE kind = 'options'
        AND json_extract(json, '$.card.requestId') IS NOT NULL
        AND json_extract(json, '$.card.answered') IS NULL
        AND coalesce(json_extract(json, '$.card.dismissed'), 0) = 0
        AND coalesce(json_extract(json, '$.card.expired'), 0) = 0
        AND json_extract(json, '$.helperIntro') IS NULL AND json_extract(json, '$.inbox') IS NULL
      ORDER BY at, rowid";

const THREADS_WITH_CARDS: &str = "
    SELECT DISTINCT thread_id FROM messages
      WHERE kind IN ('secret', 'signin', 'connector') AND at >= ?1
    UNION SELECT DISTINCT thread_id FROM messages
      WHERE kind = 'text' AND json_extract(json, '$.automation.needsYou') IS NOT NULL
        AND json_extract(json, '$.automation.copyOf') IS NULL AND at >= ?1
    UNION SELECT DISTINCT thread_id FROM messages
      WHERE kind = 'options' AND at >= ?1
        AND json_extract(json, '$.card.requestId') IS NOT NULL
        AND json_extract(json, '$.card.answered') IS NULL
        AND coalesce(json_extract(json, '$.card.dismissed'), 0) = 0";

const TOOL_CARDS: &str = "SELECT thread_id, id, json_extract(json, '$.card.tool') FROM messages
      WHERE kind = 'options' AND json_extract(json, '$.card.tool') IN (SELECT value FROM json_each(?1))
      ORDER BY rowid";

const THREAD_ROWS: &str = "SELECT
        CASE WHEN kind IN ('activity', 'screen') THEN json_remove(json, '$.tool', '$.png') ELSE json END
      FROM messages WHERE thread_id = ?1 ORDER BY rowid";

const NEWEST: &str = "SELECT id FROM messages WHERE thread_id = ?1 ORDER BY rowid DESC LIMIT 1";

pub(in crate::workspace) struct InboxSnapshot<'a> {
    db: Option<Transaction<'a>>,
    budget: Budget,
}

struct Budget(usize);

impl Budget {
    fn text(&mut self, value: ValueRef<'_>) -> io::Result<Option<String>> {
        let ValueRef::Text(bytes) = value else {
            return Ok(None);
        };
        self.0 = self.0.checked_sub(bytes.len()).ok_or_else(|| {
            io::Error::new(io::ErrorKind::FileTooLarge, "inbox exceeds its read budget")
        })?;
        Ok(Some(String::from_utf8_lossy(bytes).into_owned()))
    }

    fn column(&mut self, row: &rusqlite::Row<'_>, index: usize) -> io::Result<Option<String>> {
        self.text(sql(row.get_ref(index))?)
    }
}

impl History {
    pub(in crate::workspace) fn inbox_snapshot<T>(
        &self,
        budget: usize,
        read: impl FnOnce(&mut InboxSnapshot<'_>) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut guard = self.database.lock().expect("message database lock");
        let db = guard
            .as_mut()
            .map(|db| sql(db.transaction_with_behavior(TransactionBehavior::Deferred)))
            .transpose()?;
        read(&mut InboxSnapshot {
            db,
            budget: Budget(budget),
        })
    }
}

fn number(value: ValueRef<'_>) -> Option<Number> {
    match value {
        ValueRef::Integer(at) => Some(at.into()),
        ValueRef::Real(at) => Number::from_f64(at),
        _ => None,
    }
}

fn rows<T>(
    db: &Connection,
    statement: &str,
    params: impl rusqlite::Params,
    mut each: impl FnMut(&rusqlite::Row<'_>) -> io::Result<T>,
) -> io::Result<Vec<T>> {
    let mut query = sql(db.prepare_cached(statement))?;
    let mut cursor = sql(query.query(params))?;
    let mut out = Vec::new();
    while let Some(row) = sql(cursor.next())? {
        out.push(each(row)?);
    }
    Ok(out)
}

impl InboxMessages for InboxSnapshot<'_> {
    fn open_cards(&mut self) -> io::Result<Vec<OpenCard>> {
        let Self {
            db: Some(db),
            budget,
        } = self
        else {
            return Ok(Vec::new());
        };
        rows(db, OPEN_CARDS, [], |row| {
            Ok(OpenCard {
                thread: budget.column(row, 0)?.unwrap_or_default(),
                id: budget.column(row, 1)?.unwrap_or_default(),
                at: number(sql(row.get_ref(2))?),
                card: budget.column(row, 3)?,
                from_bot: budget.column(row, 4)?,
                copy_of: budget.column(row, 5)?,
            })
        })
    }

    fn threads_with_cards_since(&mut self, since: f64) -> io::Result<Vec<String>> {
        let Self {
            db: Some(db),
            budget,
        } = self
        else {
            return Ok(Vec::new());
        };
        rows(db, THREADS_WITH_CARDS, [since], |row| {
            Ok(budget.column(row, 0)?.unwrap_or_default())
        })
    }

    fn tool_cards(&mut self, tools: &[&str]) -> io::Result<Vec<ToolCard>> {
        let Self {
            db: Some(db),
            budget,
        } = self
        else {
            return Ok(Vec::new());
        };
        rows(db, TOOL_CARDS, [serde_json::to_string(tools)?], |row| {
            Ok(ToolCard {
                thread: budget.column(row, 0)?.unwrap_or_default(),
                id: budget.column(row, 1)?.unwrap_or_default(),
                tool: budget.column(row, 2)?.unwrap_or_default(),
            })
        })
    }

    fn thread(&mut self, thread: &str) -> io::Result<Thread> {
        let Self {
            db: Some(db),
            budget,
        } = self
        else {
            return Ok(Thread::default());
        };
        let messages = rows(db, THREAD_ROWS, [thread], |row| {
            Ok(serde_json::from_str::<Value>(
                &budget.column(row, 0)?.unwrap_or_default(),
            )?)
        })?;
        Ok(Thread::new(messages, active_leaf(db, thread)?))
    }

    fn newest_message_id(&mut self, thread: &str) -> io::Result<Option<String>> {
        let Self {
            db: Some(db),
            budget,
        } = self
        else {
            return Ok(None);
        };
        Ok(rows(db, NEWEST, [thread], |row| budget.column(row, 0))?
            .into_iter()
            .next()
            .flatten())
    }
}
