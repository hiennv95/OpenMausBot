use super::{History, MessageWriter, WorkspaceLease, sql};
use rusqlite::{Connection, params};
use serde_json::Value;
use std::io;

fn insert(tx: &Connection, thread: &str, row: &Value) -> io::Result<()> {
    let text = row["text"].as_str();
    sql(tx.execute(
        "INSERT INTO messages (thread_id, id, at, role, kind, text, json, search_text)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            thread,
            row["id"].as_str(),
            row["at"].as_u64(),
            row["role"].as_str(),
            row["kind"].as_str(),
            text,
            row.to_string(),
            text.and_then(super::search_text),
        ],
    ))?;
    Ok(())
}

impl History {
    /// All of a conversation's stored rows in storage order, or an error when they do not fit the read budget.
    pub(in crate::workspace) fn fork_source(&self, thread: &str) -> io::Result<super::Page> {
        self.full(thread)
    }
}

impl MessageWriter {
    /// Node's `importThread`: the rows and their leaf arrive together or not at all.
    pub(in crate::workspace) fn import_fork(
        &self,
        held: &WorkspaceLease,
        thread: &str,
        rows: &[Value],
        leaf: &str,
    ) -> io::Result<()> {
        held.ensure_current()?;
        self.write(held, |tx| {
            let existing: bool = sql(tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE thread_id = ?1)
                     OR EXISTS(SELECT 1 FROM thread_state WHERE thread_id = ?1)",
                [thread],
                |row| row.get(0),
            ))?;
            if existing {
                return Err(io::Error::other(
                    "Cannot import over an existing conversation",
                ));
            }
            for row in rows {
                insert(tx, thread, row)?;
            }
            super::set_leaf(tx, thread, leaf)
        })
    }

    /// Node's `importThread` with `relinked`: rows join a conversation that has some, a few of its rows change parent, and
    /// the leaf moves, together or not at all.
    pub(in crate::workspace) fn merge_rows(
        &self,
        held: &WorkspaceLease,
        thread: &str,
        rows: &[Value],
        relinked: &[(String, Option<String>)],
        leaf: Option<&str>,
    ) -> io::Result<()> {
        held.ensure_current()?;
        self.write(held, |tx| {
            for row in rows {
                insert(tx, thread, row)?;
            }
            for (id, parent) in relinked {
                sql(tx.execute(
                    "UPDATE messages SET json = json_set(json, '$.parentId', ?1) WHERE thread_id = ?2 AND id = ?3",
                    params![parent, thread, id],
                ))?;
            }
            sql(tx.execute(
                "INSERT INTO thread_state (thread_id, active_leaf_id) VALUES (?1, ?2)
                 ON CONFLICT (thread_id) DO UPDATE SET active_leaf_id = excluded.active_leaf_id",
                params![thread, leaf],
            ))?;
            Ok(())
        })
    }

    /// Node's `updateMessage` for rows whose time, role, kind and text stay: each stored row is replaced by its new form, together or not at all.
    pub(in crate::workspace) fn replace_rows(
        &self,
        held: &WorkspaceLease,
        rows: &[(String, Value)],
    ) -> io::Result<()> {
        held.ensure_current()?;
        self.write(held, |tx| {
            for (thread, row) in rows {
                sql(tx.execute(
                    "UPDATE messages SET json = ?3 WHERE thread_id = ?1 AND id = ?2",
                    params![thread, row["id"].as_str(), row.to_string()],
                ))?;
            }
            Ok(())
        })
    }

    pub(in crate::workspace) fn discard_fork(
        &self,
        held: &WorkspaceLease,
        thread: &str,
    ) -> io::Result<()> {
        self.write(held, |tx| {
            sql(tx.execute("DELETE FROM messages WHERE thread_id = ?1", [thread]))?;
            sql(tx.execute("DELETE FROM thread_state WHERE thread_id = ?1", [thread]))?;
            Ok(())
        })
    }
}
