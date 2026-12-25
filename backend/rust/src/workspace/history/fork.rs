use super::{MessageWriter, WorkspaceLease, sql};
use rusqlite::{Connection, OptionalExtension, params};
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

/// The message a fork copies up to: its ID and its words.
pub(in crate::workspace) struct ForkAnchor {
    pub id: String,
    pub text: String,
}

impl MessageWriter {
    /// Node's `createBotFork` and `createGroupFork` with `importThread`: the source's path from `leaf` (its active leaf
    /// when `None`) up to the newest user or bot text row on it, or up to `anchor`, joins `fork` with that row as its
    /// leaf, together or not at all. The rows are copied inside SQLite, so a conversation of any length forks.
    pub(in crate::workspace) fn copy_fork(
        &self,
        held: &WorkspaceLease,
        source: &str,
        fork: &str,
        leaf: Option<&str>,
        anchor: Option<&str>,
    ) -> io::Result<Option<ForkAnchor>> {
        held.ensure_current()?;
        if let Some(directory) = self.file.parent() {
            super::reject_legacy_transcript(directory, source)?;
        }
        self.write(held, |tx| {
            let existing: bool = sql(tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE thread_id = ?1)
                     OR EXISTS(SELECT 1 FROM thread_state WHERE thread_id = ?1)",
                [fork],
                |row| row.get(0),
            ))?;
            if existing {
                return Err(io::Error::other(
                    "Cannot import over an existing conversation",
                ));
            }
            let leaf = match leaf {
                Some(leaf) => Some(leaf.to_owned()),
                None => super::active_leaf(tx, source)?,
            };
            let Some(leaf) = leaf else {
                return Ok(None);
            };
            sql(tx.execute_batch(
                "CREATE TEMP TABLE IF NOT EXISTS fork_edges (id TEXT PRIMARY KEY, parent TEXT);
                 CREATE TEMP TABLE IF NOT EXISTS fork_path (id TEXT PRIMARY KEY, parent TEXT, depth INTEGER NOT NULL);
                 DELETE FROM temp.fork_edges;
                 DELETE FROM temp.fork_path;",
            ))?;
            let rows = sql(tx.execute(
                "INSERT INTO temp.fork_edges (id, parent)
                 SELECT id, CASE WHEN json_type(json, '$.parentId') IS NULL
                     THEN lag(id) OVER (ORDER BY rowid)
                     ELSE json_extract(json, '$.parentId') END
                 FROM messages WHERE thread_id = ?1",
                [source],
            ))?;
            sql(tx.execute(
                "INSERT INTO temp.fork_path (id, parent, depth)
                 WITH RECURSIVE path(id, parent, depth) AS (
                     SELECT id, parent, 0 FROM temp.fork_edges WHERE id = ?1
                     UNION ALL
                     SELECT fork_edges.id, fork_edges.parent, path.depth + 1
                     FROM temp.fork_edges JOIN path ON fork_edges.id = path.parent
                     WHERE path.depth < ?2
                 ) SELECT id, parent, min(depth) FROM path GROUP BY id",
                params![leaf, rows],
            ))?;
            let found = sql(tx
                .query_row(
                    "SELECT fork_path.id, fork_path.depth, json_extract(messages.json, '$.text')
                     FROM temp.fork_path JOIN messages ON messages.thread_id = ?1 AND messages.id = fork_path.id
                     WHERE json_extract(messages.json, '$.kind') = 'text'
                       AND json_extract(messages.json, '$.role') IN ('user', 'bot')
                       AND (?2 IS NULL OR fork_path.id = ?2)
                     ORDER BY fork_path.depth LIMIT 1",
                    params![source, anchor],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, Option<String>>(2)?,
                        ))
                    },
                )
                .optional())?;
            let Some((id, depth, text)) = found else {
                return Ok(None);
            };
            sql(tx.execute(
                "INSERT INTO messages (thread_id, id, at, role, kind, text, json, search_text)
                 SELECT ?1, messages.id, messages.at, messages.role, messages.kind, messages.text,
                     CASE WHEN json_type(messages.json, '$.parentId') IS NULL
                         THEN json_set(messages.json, '$.parentId', fork_path.parent)
                         ELSE messages.json END,
                     messages.search_text
                 FROM temp.fork_path JOIN messages ON messages.thread_id = ?2 AND messages.id = fork_path.id
                 WHERE fork_path.depth >= ?3
                 ORDER BY fork_path.depth DESC",
                params![fork, source, depth],
            ))?;
            sql(tx.execute_batch("DELETE FROM temp.fork_edges; DELETE FROM temp.fork_path;"))?;
            super::set_leaf(tx, fork, &id)?;
            Ok(Some(ForkAnchor {
                id,
                text: text.unwrap_or_default(),
            }))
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
