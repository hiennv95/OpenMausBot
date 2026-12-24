use super::{
    LiveOutcome, MessageWriter, Settlement, active_leaf, exists, now_ms, pending_turn, settle_turn,
    sql, update_message,
};
use crate::workspace::turn_target::TurnTarget;
use omb_backend::{engine::probe_process::RunnerGroup, workspace_lease::WorkspaceLease};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io;

const KIND: &str = "rust.claude.stop.pending";
const RUNNER: &str = "rust.claude.runner";

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct StopIntent {
    bot_id: String,
    turn_id: String,
    request_id: String,
    #[serde(default)]
    runner_exited: bool,
}

impl StopIntent {
    fn matches(&self, target: &TurnTarget, turn: &str, request: &str) -> bool {
        self.bot_id == target.bot_id && self.turn_id == turn && self.request_id == request
    }
}

enum PendingStop {
    AwaitingExit,
    Ready { turn_id: String, user: Value },
}

impl MessageWriter {
    pub(in crate::workspace) fn record_runner(
        &self,
        held: &WorkspaceLease,
        thread: &str,
        runner: &RunnerGroup,
    ) -> io::Result<()> {
        held.ensure_current()?;
        self.write(held, |tx| {
            create_receipts(tx)?;
            sql(tx.execute(
                "INSERT OR REPLACE INTO command_receipts(kind, key, at, result) VALUES (?1, ?2, ?3, ?4)",
                params![RUNNER, thread, now_ms()?, serde_json::to_string(runner)?],
            ))?;
            Ok(())
        })
    }

    pub(in crate::workspace) fn runner(
        &self,
        held: &WorkspaceLease,
        thread: &str,
    ) -> io::Result<Option<RunnerGroup>> {
        held.ensure_current()?;
        if !exists(&self.file)? {
            return Ok(None);
        }
        self.write(held, |tx| {
            read(tx, RUNNER, thread)?
                .map(|raw| serde_json::from_str(&raw).map_err(io::Error::from))
                .transpose()
        })
    }

    pub(in crate::workspace) fn runner_threads(
        &self,
        held: &WorkspaceLease,
    ) -> io::Result<Vec<String>> {
        held.ensure_current()?;
        if !exists(&self.file)? {
            return Ok(Vec::new());
        }
        self.write(held, |tx| {
            create_receipts(tx)?;
            let mut rows = sql(tx.prepare("SELECT key FROM command_receipts WHERE kind = ?1"))?;
            sql(rows
                .query_map(params![RUNNER], |row| row.get(0))
                .and_then(Iterator::collect))
        })
    }

    pub(in crate::workspace) fn forget_runner(
        &self,
        held: &WorkspaceLease,
        thread: &str,
    ) -> io::Result<()> {
        held.ensure_current()?;
        self.write(held, |tx| delete(tx, RUNNER, thread))
    }

    /// Call only once no process of the thread's runner is left.
    pub(in crate::workspace) fn confirm_abandoned_stop(
        &self,
        held: &WorkspaceLease,
        target: &TurnTarget,
        exact_turn: Option<&str>,
    ) -> io::Result<()> {
        held.ensure_current()?;
        if !exists(&self.file)? {
            return Ok(());
        }
        self.write(held, |tx| {
            let Some(raw) = read(tx, KIND, &target.thread)? else {
                return Ok(());
            };
            let mut saved: StopIntent = serde_json::from_str(&raw)?;
            if saved.bot_id == target.bot_id
                && !saved.runner_exited
                && exact_turn.is_none_or(|id| id == saved.turn_id)
            {
                saved.runner_exited = true;
                sql(tx.execute(
                    "UPDATE command_receipts SET result = ?1 WHERE kind = ?2 AND key = ?3",
                    params![serde_json::to_string(&saved)?, KIND, target.thread],
                ))?;
            }
            Ok(())
        })
    }

    pub(in crate::workspace) fn cancel_bot_turn(
        &self,
        held: &WorkspaceLease,
        target: &TurnTarget,
        turn: &str,
        user_id: &str,
    ) -> io::Result<Option<Value>> {
        held.ensure_current()?;
        self.write(held, |tx| {
            let thread = &target.thread;
            let (mut user, _) = pending_turn(tx, thread, turn, user_id, true)?;
            let intended = StopIntent {
                bot_id: target.bot_id.clone(),
                turn_id: turn.to_owned(),
                request_id: user_id.to_owned(),
                runner_exited: false,
            };
            if let Some(raw) = read(tx, KIND, thread)? {
                let saved: StopIntent = serde_json::from_str(&raw)?;
                if saved == intended && (user["requestCancelled"] == true || user["role"] != "user")
                {
                    return Ok(None);
                }
                return Err(io::Error::other("conflicting Claude Stop intent"));
            }
            create_receipts(tx)?;
            sql(tx.execute(
                "INSERT INTO command_receipts(kind, key, at, result) VALUES (?1, ?2, ?3, ?4)",
                params![KIND, thread, now_ms()?, serde_json::to_string(&intended)?],
            ))?;
            if user["role"] == "user" {
                user["requestCancelled"] = json!(true);
            }
            update_message(tx, thread, &user)?;
            Ok(Some(user))
        })
    }

    /// The row, if a Stop while nothing runs had not marked it yet.
    pub(in crate::workspace) fn cancel_idle_request(
        &self,
        held: &WorkspaceLease,
        thread: &str,
        request_id: &str,
    ) -> io::Result<Option<Value>> {
        held.ensure_current()?;
        self.write(held, |tx| {
            let Some(raw) = sql(tx
                .query_row(
                    "SELECT json FROM messages WHERE thread_id = ?1 AND id = ?2",
                    params![thread, request_id],
                    |row| row.get::<_, String>(0),
                )
                .optional())?
            else {
                return Ok(None);
            };
            let mut user: Value = serde_json::from_str(&raw)?;
            if user["requestCancelled"] == true {
                return Ok(None);
            }
            user["requestCancelled"] = json!(true);
            update_message(tx, thread, &user)?;
            Ok(Some(user))
        })
    }

    pub(in crate::workspace) fn confirm_stop_runner_exit(
        &self,
        held: &WorkspaceLease,
        target: &TurnTarget,
        turn: &str,
        request_id: &str,
    ) -> io::Result<()> {
        held.ensure_current()?;
        self.write(held, |tx| {
            let raw = read(tx, KIND, &target.thread)?
                .ok_or_else(|| io::Error::other("missing Claude Stop intent"))?;
            let mut saved: StopIntent = serde_json::from_str(&raw)?;
            if !saved.matches(target, turn, request_id) {
                return Err(io::Error::other("conflicting Claude Stop intent"));
            }
            saved.runner_exited = true;
            sql(tx.execute(
                "UPDATE command_receipts SET result = ?3 WHERE kind = ?1 AND key = ?2",
                params![KIND, target.thread, serde_json::to_string(&saved)?],
            ))?;
            Ok(())
        })
    }

    pub(in crate::workspace) fn recover_bot_stop(
        &self,
        held: &WorkspaceLease,
        target: &TurnTarget,
        exact_turn: Option<&str>,
    ) -> io::Result<Option<(String, Settlement)>> {
        held.ensure_current()?;
        if !exists(&self.file)? {
            if self.db.lock().expect("message writer lock").is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "open messages database disappeared",
                ));
            }
            return Ok(None);
        }
        self.write(held, |tx| {
            let (turn_id, user) = match pending(tx, &target.bot_id, &target.thread, exact_turn)? {
                Some(PendingStop::Ready { turn_id, user }) => (turn_id, user),
                Some(PendingStop::AwaitingExit) => {
                    return Err(io::Error::other("Claude Stop runner exit is unconfirmed"));
                }
                None => return Ok(None),
            };
            let saved = settle_turn(
                tx,
                &target.thread,
                &target.bot_id,
                &turn_id,
                user,
                &LiveOutcome::Stopped,
                &[],
            )?;
            delete(tx, KIND, &target.thread)?;
            Ok(Some((turn_id, saved)))
        })
    }
}

pub(super) fn has_pending(tx: &Connection, bot_id: &str, thread: &str) -> io::Result<bool> {
    Ok(pending(tx, bot_id, thread, None)?.is_some())
}

fn pending(
    tx: &Connection,
    bot_id: &str,
    thread: &str,
    exact_turn: Option<&str>,
) -> io::Result<Option<PendingStop>> {
    let Some(raw) = read(tx, KIND, thread)? else {
        return Ok(None);
    };
    let intent: StopIntent = serde_json::from_str(&raw)?;
    if exact_turn.is_some_and(|id| id != intent.turn_id) {
        return Ok(None);
    }
    if !intent.runner_exited {
        return Ok(Some(PendingStop::AwaitingExit));
    }
    if intent.bot_id == bot_id
        && let Some(user) = owned_request(tx, thread, &intent)?
    {
        return Ok(Some(PendingStop::Ready {
            turn_id: intent.turn_id,
            user,
        }));
    }
    delete(tx, KIND, thread)?;
    Ok(None)
}

fn owned_request(tx: &Connection, thread: &str, intent: &StopIntent) -> io::Result<Option<Value>> {
    let user: Option<String> = sql(tx
        .query_row(
            "SELECT json FROM messages WHERE thread_id = ?1 AND id = ?2",
            params![thread, intent.request_id],
            |row| row.get(0),
        )
        .optional())?;
    let Some(raw) = user else { return Ok(None) };
    let user: Value = serde_json::from_str(&raw)?;
    if user["requestCancelled"] != true || user["requestPending"] != true {
        return Ok(None);
    }
    let Some(leaf) = active_leaf(tx, thread)? else {
        return Ok(None);
    };
    if leaf == intent.request_id {
        return Ok(Some(user));
    }
    let owns_reply: bool = sql(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE thread_id = ?1 AND id = ?2
         AND role = 'bot' AND json_extract(json, '$.turnId') = ?3 AND json_extract(json, '$.requestMessageId') = ?4
         AND (kind = 'text' AND json_extract(json, '$.turnTerminal') IS NOT 1
              OR kind = 'activity'
              OR kind = 'options' AND json_extract(json, '$.card.requestType') IN ('permission', 'question')))",
        params![thread, leaf, intent.turn_id, intent.request_id],
        |row| row.get(0),
    ))?;
    Ok(owns_reply.then_some(user))
}

pub(super) fn clear_matched(
    tx: &Connection,
    target: &TurnTarget,
    turn: &str,
    request: &str,
) -> io::Result<()> {
    if let Some(raw) = read(tx, KIND, &target.thread)? {
        let saved: StopIntent = serde_json::from_str(&raw)?;
        if !saved.matches(target, turn, request) || !saved.runner_exited {
            return Err(io::Error::other("conflicting Claude Stop intent"));
        }
        delete(tx, KIND, &target.thread)?;
    }
    Ok(())
}

fn create_receipts(tx: &Connection) -> io::Result<()> {
    sql(tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS command_receipts (
            kind TEXT NOT NULL, key TEXT NOT NULL, at INTEGER NOT NULL, result TEXT NOT NULL,
            PRIMARY KEY (kind, key)
        )",
    ))
}

fn read(tx: &Connection, kind: &str, thread: &str) -> io::Result<Option<String>> {
    let present: bool = sql(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'command_receipts')",
        [], |row| row.get(0),
    ))?;
    if !present {
        return Ok(None);
    }
    sql(tx
        .query_row(
            "SELECT result FROM command_receipts WHERE kind = ?1 AND key = ?2",
            params![kind, thread],
            |row| row.get(0),
        )
        .optional())
}

fn delete(tx: &Connection, kind: &str, thread: &str) -> io::Result<()> {
    sql(tx.execute(
        "DELETE FROM command_receipts WHERE kind = ?1 AND key = ?2",
        params![kind, thread],
    ))?;
    Ok(())
}
