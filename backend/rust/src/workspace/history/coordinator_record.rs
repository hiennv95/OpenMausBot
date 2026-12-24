use super::{History, sql};
use crate::workspace::now_ms;
use omb_backend::workspace_lease::WorkspaceLease;
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde_json::{Value, json};
use std::io;
use std::sync::LazyLock;

/// Pinned Node's own words for a cut turn it does not run again (`RERUN_SUPERSEDED`).
const SUPERSEDED: &str = "cut by a restart; newer work in this conversation started before it could run again, so it was not run again";

/// When this process began; a row started after it is this process's own and is ended by whoever began it.
static STARTED: LazyLock<u64> = LazyLock::new(|| now_ms().unwrap_or(0));

impl History {
    pub(in crate::workspace) fn note_start() {
        LazyLock::force(&STARTED);
    }

    /// Node keeps a turn its shutdown cut as `running` in `runtime.db` and runs it again when it next opens the
    /// folder. A turn that ended here answered or stopped that request, so its record ends as Node ends one that
    /// newer work overtook. A record that handed out work is left for Node to judge.
    pub(in crate::workspace) fn end_cut_turns(
        lease: &WorkspaceLease,
        thread: &str,
    ) -> io::Result<()> {
        let file = lease.directory().join("runtime.db");
        if !file.try_exists()? {
            return Ok(());
        }
        let mut db = sql(Connection::open_with_flags(
            file,
            OpenFlags::SQLITE_OPEN_READ_WRITE,
        ))?;
        sql(db.busy_timeout(std::time::Duration::from_millis(250)))?;
        let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
        let cut: Vec<(String, String)> = {
            let mut rows = sql(tx.prepare(
                "SELECT id, json FROM assignments AS turn
                 WHERE assignee_thread_id = ?1 AND parent_id IS NULL
                   AND (status = 'running' OR (status = 'queued' AND json_extract(json, '$.restart') = 'rerun'))
                   AND COALESCE(json_extract(json, '$.startedAt'), 0) < ?2
                   AND NOT EXISTS (SELECT 1 FROM assignments WHERE parent_id = turn.id)",
            ))?;
            sql(sql(rows.query_map((thread, *STARTED as i64), |row| {
                Ok((row.get(0)?, row.get(1)?))
            }))?
            .collect())?
        };
        let now = now_ms()?;
        for (id, record) in cut {
            let mut record: Value = serde_json::from_str(&record)?;
            let fields = record.as_object_mut().ok_or(io::ErrorKind::InvalidData)?;
            for key in [
                "question",
                "decide",
                "answer",
                "answeredBy",
                "restart",
                "carrying",
            ] {
                fields.shift_remove(key);
            }
            if fields.get("result").is_none_or(|result| result == "") {
                fields.insert("result".into(), json!(SUPERSEDED));
            }
            fields.insert("status".into(), json!("failed"));
            fields.insert("outcome".into(), json!("interrupted"));
            fields.insert("outcomeDetail".into(), json!(SUPERSEDED));
            for key in ["finishedAt", "lastActivityAt", "reportedAt"] {
                fields.insert(key.into(), json!(now));
            }
            sql(tx.execute(
                "UPDATE assignments SET status = 'failed', finished_at = ?2, json = ?3 WHERE id = ?1",
                params![id, now, record.to_string()],
            ))?;
            sql(tx.execute(
                "INSERT INTO assignment_events (assignment_id, at, kind, detail) VALUES (?1, ?2, 'settled', ?3)",
                params![id, now, format!("failed: interrupted — {SUPERSEDED}")],
            ))?;
        }
        sql(tx.commit())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_threads_own_cut_turns_that_handed_out_nothing_end() {
        let dir = tempfile::tempdir().expect("fixture directory");
        let db = Connection::open(dir.path().join("runtime.db")).expect("runtime.db");
        db.execute_batch(
            "CREATE TABLE assignments (id TEXT PRIMARY KEY, parent_id TEXT, status TEXT, assignee_thread_id TEXT, finished_at INTEGER, json TEXT);
             CREATE TABLE assignment_events (id INTEGER PRIMARY KEY, assignment_id TEXT, at INTEGER, kind TEXT, detail TEXT);",
        )
        .expect("schema");
        for (id, parent, status, thread, restart) in [
            ("cut", None, "running", "t", None),
            ("rerun", None, "queued", "t", Some("rerun")),
            ("waiting-its-turn", None, "queued", "t", None),
            ("handed-out", None, "running", "t", None),
            ("child", Some("handed-out"), "running", "t", None),
            ("elsewhere", None, "running", "other", None),
            ("done", None, "completed", "t", None),
        ] {
            let mut record = json!({"id": id, "status": status, "result": "", "future": 1});
            if let Some(restart) = restart {
                record["restart"] = json!(restart);
            }
            db.execute(
                "INSERT INTO assignments VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
                params![id, parent, status, thread, record.to_string()],
            )
            .expect("row");
        }
        let lease = WorkspaceLease::acquire(dir.path()).expect("fixture lease");
        History::end_cut_turns(&lease, "t").expect("ended");

        let mut rows = db
            .prepare("SELECT id, json FROM assignments WHERE status = 'failed' ORDER BY id")
            .expect("query");
        let ended: Vec<(String, String)> = rows
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("rows")
            .collect::<Result<_, _>>()
            .expect("rows");
        assert_eq!(
            ended.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
            ["cut", "rerun"]
        );
        for (_, record) in ended {
            let record: Value = serde_json::from_str(&record).expect("record");
            assert_eq!(record["outcome"], "interrupted");
            assert_eq!(record["future"], 1);
            assert_eq!(record.get("restart"), None);
        }
    }
}
