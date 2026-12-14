use super::{History, set_leaf, sql, write_messages};
use omb_backend::{registry::invalidate_bot_thread_resume, workspace_lease::WorkspaceLease};
use std::io;

pub(in crate::workspace) enum BranchSelection {
    Selected(String),
    Missing,
}

impl History {
    pub(in crate::workspace) fn select_branch(
        lease: &WorkspaceLease,
        bot: &str,
        thread: &str,
        message: &str,
    ) -> io::Result<BranchSelection> {
        write_messages(lease, |tx| {
            let exists: bool = sql(tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE thread_id = ?1 AND id = ?2)",
                (thread, message),
                |row| row.get(0),
            ))?;
            if !exists {
                return Ok(BranchSelection::Missing);
            }
            sql(tx.pragma_update(None, "temp_store", "FILE"))?;
            sql(tx.execute(
                "CREATE TEMP TABLE branch_children (
                    parent TEXT PRIMARY KEY, id TEXT NOT NULL
                 ) WITHOUT ROWID",
                [],
            ))?;
            let edges = sql(tx.execute(
                "INSERT INTO branch_children(parent, id)
                 SELECT parent, id FROM (
                     SELECT id, at, rowid,
                         CASE WHEN json_type(json, '$.parentId') IS NULL
                              THEN lag(id) OVER (ORDER BY rowid)
                              ELSE json_extract(json, '$.parentId') END AS parent
                     FROM messages WHERE thread_id = ?1
                 ) WHERE parent IS NOT NULL
                 ORDER BY at, rowid
                 ON CONFLICT(parent) DO UPDATE SET id = excluded.id",
                [thread],
            ))?;
            let (leaf, cyclic): (String, bool) = sql(tx.query_row(
                "WITH RECURSIVE path(id, depth, found_leaf) AS (
                     VALUES (?1, 0, 0)
                     UNION ALL
                     SELECT coalesce(child.id, path.id), path.depth + 1, child.id IS NULL
                     FROM path LEFT JOIN branch_children child ON child.parent = path.id
                     WHERE NOT path.found_leaf AND path.depth < ?2
                 )
                 SELECT id, NOT found_leaf FROM path
                 WHERE found_leaf OR depth = ?2 LIMIT 1",
                (message, edges + 1),
                |row| Ok((row.get(0)?, row.get(1)?)),
            ))?;
            if cyclic {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "cyclic conversation branch",
                ));
            }
            set_leaf(tx, thread, &leaf)?;
            // The registry must invalidate the old engine session before this leaf can commit.
            invalidate_bot_thread_resume(lease, bot, thread)?;
            Ok(BranchSelection::Selected(leaf))
        })
    }
}
