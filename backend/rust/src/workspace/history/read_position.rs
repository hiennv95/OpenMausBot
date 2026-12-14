use super::{History, active_leaf, sql};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use std::io;

pub(in crate::workspace) enum ReadPosition {
    Held,
    Through(Option<String>),
}

impl History {
    pub(in crate::workspace) fn read_position(
        &self,
        thread: &str,
        held: Option<&str>,
    ) -> io::Result<ReadPosition> {
        let mut guard = self.database.lock().expect("message database lock");
        let Some(db) = guard.as_mut() else {
            return Ok(if held == Some("") {
                ReadPosition::Held
            } else {
                ReadPosition::Through(None)
            });
        };
        let tx = sql(db.transaction_with_behavior(TransactionBehavior::Deferred))?;
        let leaf = active_leaf(&tx, thread)?;
        let position = sql(tx
            .query_row(
                "SELECT id FROM messages WHERE thread_id = ?1 AND id = ?2",
                (thread, &leaf),
                |row| row.get::<_, String>(0),
            )
            .optional())?;
        let Some(held) = held else {
            return Ok(ReadPosition::Through(position));
        };
        let held_row: Option<i64> = sql(tx
            .query_row(
                "SELECT rowid FROM messages WHERE thread_id = ?1 AND id = ?2",
                (thread, held),
                |row| row.get(0),
            )
            .optional())?;
        if !held.is_empty() && held_row.is_none() {
            return Ok(ReadPosition::Through(position));
        }
        let mut reached = held.is_empty();
        let mut new_reply = false;
        visit_branch(&tx, thread, position.clone(), |_, written, reply| {
            reached |= held_row == Some(written);
            new_reply = reply && held_row.is_none_or(|held_at| written > held_at);
            !new_reply
        })?;
        Ok(if reached && !new_reply {
            ReadPosition::Held
        } else {
            ReadPosition::Through(position)
        })
    }

    #[cfg(feature = "contract-fixture")]
    pub(in crate::workspace) fn held_from(&self, thread: &str) -> io::Result<String> {
        let mut guard = self.database.lock().expect("message database lock");
        let Some(db) = guard.as_mut() else {
            return Ok(String::new());
        };
        let tx = sql(db.transaction_with_behavior(TransactionBehavior::Deferred))?;
        let Some(leaf) = active_leaf(&tx, thread)? else {
            return Ok(String::new());
        };
        let latest: Option<(i64, String)> = sql(tx
            .query_row(
                "SELECT rowid, id FROM messages WHERE thread_id = ?1 ORDER BY rowid DESC LIMIT 1",
                [thread],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional())?;
        let Some((_, newest)) = latest else {
            return Ok(String::new());
        };
        if leaf == newest {
            return Ok(leaf);
        }
        let mut held = None::<(i64, String)>;
        visit_branch(&tx, thread, Some(leaf), |id, written, _| {
            if held.as_ref().is_none_or(|(latest, _)| written > *latest) {
                held = Some((written, id.to_owned()));
            }
            id != newest
        })?;
        Ok(held.map(|(_, id)| id).unwrap_or_default())
    }
}

fn visit_branch(
    db: &Connection,
    thread: &str,
    mut current: Option<String>,
    mut visit: impl FnMut(&str, i64, bool) -> bool,
) -> io::Result<()> {
    let mut remaining: u64 = sql(db.query_row(
        "SELECT count(*) FROM messages WHERE thread_id = ?1",
        [thread],
        |row| row.get(0),
    ))?;
    let mut message = sql(db.prepare(
        "SELECT m.rowid, m.role = 'bot' AND m.kind NOT IN ('activity', 'screen', 'digest', 'compaction'),
            CASE WHEN json_type(m.json, '$.parentId') IS NULL THEN
                (SELECT p.id FROM messages p WHERE p.thread_id = ?1 AND p.rowid < m.rowid
                 ORDER BY p.rowid DESC LIMIT 1)
                ELSE json_extract(m.json, '$.parentId') END
         FROM messages m WHERE m.thread_id = ?1 AND m.id = ?2",
    ))?;
    while let Some(id) = current {
        let Some((written, reply, parent)): Option<(i64, bool, Option<String>)> = sql(message
            .query_row((thread, &id), |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .optional())?
        else {
            break;
        };
        remaining = remaining.checked_sub(1).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "cyclic conversation branch")
        })?;
        if !visit(&id, written, reply) {
            break;
        }
        current = parent.filter(|id| !id.is_empty());
    }
    Ok(())
}
