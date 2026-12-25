mod bot_lifecycle;
mod bot_link_dial;
mod bot_link_file;
mod bot_link_local;
mod bot_link_run;
pub(super) use bot_link_run::Runs;
mod card_records;
mod coordinator_wake;
mod records;
pub(super) use coordinator_wake::Coordinator;
pub(in crate::workspace) use coordinator_wake::reopen_handed;
pub(super) use records::Records;
mod bot_link_sync;
pub(crate) use bot_link_local::{LinkSession, guard};
mod branch;
mod cloud_send;
mod coordinator_record;
mod edits;
mod export;
mod fork;
mod goals;
mod inbox_reads;
pub(in crate::workspace) mod message_file;
mod move_body;
mod move_freeze;
pub(crate) use move_freeze::{Freeze, Gate, gate};
mod move_hold;
mod move_mcp;
mod move_size;
mod move_state;
pub(super) use move_hold::bot_turn_refusal;
mod newest;
mod notifications;
mod queue;
mod queued;
mod quote;
mod read_position;
#[cfg(feature = "contract-fixture")]
mod room_queue;
mod room_summary;
#[cfg(feature = "contract-fixture")]
mod room_turn;
pub(super) mod search;
mod stop;
pub(super) use newest::Newest;
#[cfg(feature = "contract-fixture")]
pub(super) use room_queue::{
    RoomDrain, RoomLine, RoomQueued, RoomRoute, RoomStart, RoomSteerClaim,
};
#[cfg(feature = "contract-fixture")]
pub(super) use room_turn::{RoomTurn, Steered};

use super::turn_text::DataContext;
use super::{FixtureRouter, message_limit};
use super::{now_ms, timestamp, turn_text::TurnText};
use axum::extract::{Path as RoutePath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{
    Json, Router,
    body::{Body, Bytes},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
pub(super) use branch::BranchSelection;
pub(super) use edits::EditSource;
pub(super) use notifications::NotificationEdit;
use omb_backend::engine::prompt::{Role, TranscriptLine, TurnHistory};
use omb_backend::workspace_lease::WorkspaceLease;
pub(super) use queue::QueueRecovery;
pub(super) use queue::QueuedSend;
pub(super) use queue::StartedTurn;
pub(super) use queue::{QueueCancellation, SteerClaim, SteeringBatch};
pub(super) use quote::ReplyTarget;
pub(super) use read_position::ReadPosition;
use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::convert::Infallible;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::{Mutex as LeaseMutex, OwnedSemaphorePermit, Semaphore};

const MAX_ROW_BYTES: usize = 256 * 1024;
const MAX_PAGE_BYTES: usize = 1024 * 1024;
#[cfg(feature = "contract-fixture")]
pub(super) const FIXTURE_APPROVAL_COMMAND: &str = "echo fixture-approval";
pub(super) const RESTART_INTERRUPTED: &str = "turn interrupted — OpenMausBot restarted";
const PAGE_ROWS: &str = "WHEN kind = 'screen'
    AND json_type(json, '$.png') = 'text' AND json_extract(json, '$.png') <> ''
    THEN json_set(json_remove(json, '$.png'), '$.hasImage', json('true')) ELSE json END
    FROM messages WHERE thread_id = ?1";

pub(super) struct History {
    directory: PathBuf,
    database: Mutex<Option<Connection>>,
}

/// The read-write `messages.db` connection, opened only for a writable workspace.
pub(super) struct MessageWriter {
    file: PathBuf,
    db: Mutex<Option<Connection>>,
}

impl MessageWriter {
    pub(super) fn open(
        _settled: &super::projection::SettledRows,
        lease: &WorkspaceLease,
    ) -> io::Result<Self> {
        let file = lease.directory().join("messages.db");
        let db = if exists(&file)? {
            Some(Self::connect(&file)?)
        } else {
            None
        };
        Ok(Self {
            file,
            db: Mutex::new(db),
        })
    }

    fn connect(file: &Path) -> io::Result<Connection> {
        let db = sql(Connection::open_with_flags(
            file,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        ))?;
        sql(db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true))?;
        sql(db.busy_timeout(std::time::Duration::from_millis(250)))?;
        // A restored backup is one file in rollback mode; pinned Node also turns it to WAL as it opens it.
        let mode = db.query_row("PRAGMA journal_mode = WAL", [], |row| {
            row.get::<_, String>(0)
        });
        if sql(mode)? != "wal" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsupported workspace layout: messages.db is not in WAL mode",
            ));
        }
        sql(db.pragma_update(None, "synchronous", "FULL"))?;
        Ok(db)
    }

    fn initialize(file: &Path, held: &WorkspaceLease) -> io::Result<()> {
        held.ensure_current()?;
        for sidecar in ["messages.db-wal", "messages.db-shm", "messages.db-journal"] {
            if exists(&file.with_file_name(sidecar))? {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "messages.db is absent with an existing SQLite sidecar",
                ));
            }
        }
        let stage = tempfile::Builder::new()
            .prefix(".messages-db-")
            .tempfile_in(held.directory())?;
        let mut db = sql(Connection::open_with_flags(
            stage.path(),
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        ))?;
        sql(db.pragma_update(None, "synchronous", "FULL"))?;
        let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
        sql(tx.execute_batch(include_str!("history/message_schema.sql")))?;
        sql(tx.commit())?;
        sql(db.pragma_update(None, "journal_mode", "WAL"))?;
        sql(db.close().map_err(|(_, cause)| cause))?;
        stage.as_file().sync_all()?;
        held.ensure_current()?;
        stage.persist_noclobber(file).map_err(|cause| cause.error)?;
        held.open_root()?.sync_all()?;
        Ok(())
    }

    pub(super) fn start_bot_turn(
        &self,
        held: &WorkspaceLease,
        bot: &str,
        thread: &str,
        text: &TurnText,
        send_id: Option<&str>,
    ) -> io::Result<TurnStart> {
        held.ensure_current()?;
        reject_legacy_transcript(held.directory(), thread)?;
        if !exists(&self.file)? {
            let guard = self.db.lock().expect("message writer lock");
            if !exists(&self.file)? {
                if guard.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        "open messages database disappeared",
                    ));
                }
                Self::initialize(&self.file, held)?;
            }
        }
        self.write(held, |tx| start_bot_turn(tx, bot, thread, text, send_id))
    }

    pub(super) fn commit_bot_reply(
        &self,
        held: &WorkspaceLease,
        target: &super::turn_target::TurnTarget,
        turn: &str,
        user_id: &str,
        reply: &str,
        item_id: &str,
    ) -> io::Result<Value> {
        held.ensure_current()?;
        self.write(held, |tx| {
            pending_turn(tx, &target.thread, turn, user_id, false)?;
            append_live_answer(tx, &target.thread, turn, user_id, reply, item_id)
        })
    }

    pub(super) fn finish_bot_turn(
        &self,
        held: &WorkspaceLease,
        target: &super::turn_target::TurnTarget,
        turn: &str,
        user_id: &str,
        outcome: &LiveOutcome,
    ) -> io::Result<Settlement> {
        held.ensure_current()?;
        self.write(held, |tx| {
            let (user, _) = pending_turn(
                tx,
                &target.thread,
                turn,
                user_id,
                matches!(
                    outcome,
                    LiveOutcome::Stopped | LiveOutcome::Interrupted(_) | LiveOutcome::Cut
                ),
            )?;
            let saved = settle_turn(tx, &target.thread, &target.bot_id, turn, user, outcome, &[])?;
            if matches!(
                outcome,
                LiveOutcome::Stopped | LiveOutcome::Interrupted(_) | LiveOutcome::Cut
            ) {
                stop::clear_matched(tx, target, turn, user_id)?;
            }
            Ok(saved)
        })
    }

    pub(super) fn fail_bot_turn_start(
        &self,
        held: &WorkspaceLease,
        target: &super::turn_target::TurnTarget,
        user_id: &str,
        public_cause: &str,
        setup: bool,
    ) -> io::Result<Value> {
        held.ensure_current()?;
        self.write(held, |tx| {
            require_pending_request(tx, &target.thread, user_id)?;
            let id = uuid::Uuid::new_v4().to_string();
            let mut row = json!({
                "id": id, "at": now_ms()?, "parentId": user_id, "role": "bot",
                "kind": "activity",
                "tool": failure_tool(public_cause, &Value::Null),
            });
            if setup {
                row["requestMessageId"] = json!(user_id);
                row["tool"]["setup"] = json!(true);
            } else {
                row["turnSucceeded"] = json!(false);
            }
            insert_live_summary(tx, &target.thread, &row)?;
            set_leaf(tx, &target.thread, &id)?;
            Ok(row)
        })
    }

    pub(super) fn fail_running_bot_turn(
        &self,
        held: &WorkspaceLease,
        target: &super::turn_target::TurnTarget,
        turn: &str,
        user_id: &str,
        (public_cause, facts): (&str, &Value),
        completion: Option<&Completion>,
    ) -> io::Result<FailedTurn> {
        held.ensure_current()?;
        self.write(held, |tx| {
            let thread = &target.thread;
            let (user, partial) = pending_turn(tx, thread, turn, user_id, false)?;
            let at = now_ms()?;
            let terminal = partial
                .map(|mut row| {
                    row["turnTerminal"] = json!(true);
                    row["turnCompletedAt"] = json!(at);
                    row["turnSucceeded"] = json!(false);
                    update_message(tx, thread, &row)?;
                    Ok::<_, io::Error>(row)
                })
                .transpose()?;
            let parent = active_leaf(tx, thread)?
                .ok_or_else(|| io::Error::other("missing live turn leaf"))?;
            let mut id = parent;
            let activity = (facts["written"] != true)
                .then(|| {
                    let row = json!({
                        "id": uuid::Uuid::new_v4().to_string(), "at": at, "parentId": id, "role": "bot", "kind": "activity",
                        "requestMessageId": user_id,
                        "tool": failure_tool(public_cause, facts),
                    });
                    insert_live_summary(tx, thread, &row)?;
                    Ok::<_, io::Error>(row)
                })
                .transpose()?;
            if let Some(row) = &activity {
                id = row["id"].as_str().unwrap_or_default().to_owned();
            }
            let notice = facts["notice"]
                .as_object()
                .map(|tool| {
                    let row = json!({
                        "id": uuid::Uuid::new_v4().to_string(), "at": at, "parentId": id, "role": "bot",
                        "kind": "activity", "tool": tool,
                    });
                    insert_live_summary(tx, thread, &row)?;
                    Ok::<_, io::Error>(row)
                })
                .transpose()?;
            let digest = append_plain_turn_digest(
                tx,
                (thread, &target.bot_id, turn),
                &user,
                terminal.as_ref(),
                notice.as_ref().map_or(&id, |row| row["id"].as_str().unwrap_or_default()),
                PlainTurnDigest {
                    at,
                    succeeded: false,
                    error: Some(public_cause),
                    completion,
                },
            )?;
            Ok((terminal, activity, notice, digest))
        })
    }

    /// A quiet activity line at the end of a conversation, which no model reads.
    pub(super) fn append_activity(
        &self,
        held: &WorkspaceLease,
        thread: &str,
        body: Value,
    ) -> io::Result<Value> {
        self.write(held, |tx| {
            let id = uuid::Uuid::new_v4().to_string();
            let mut row = json!({
                "id": id, "at": now_ms()?, "parentId": active_leaf(tx, thread)?, "role": "bot",
            });
            if let (Some(row), Value::Object(body)) = (row.as_object_mut(), body) {
                row.extend(body);
            }
            insert_live_summary(tx, thread, &row)?;
            set_leaf(tx, thread, &id)?;
            Ok(row)
        })
    }

    /// Sets fields of a stored row; the row as it now stands, or none when it is gone.
    pub(super) fn patch_row(
        &self,
        held: &WorkspaceLease,
        thread: &str,
        id: &str,
        fields: Value,
    ) -> io::Result<Option<Value>> {
        self.write(held, |tx| {
            let Some(raw) = sql(tx
                .query_row(
                    "SELECT json FROM messages WHERE thread_id = ?1 AND id = ?2",
                    params![thread, id],
                    |row| row.get::<_, String>(0),
                )
                .optional())?
            else {
                return Ok(None);
            };
            let mut row: Value = serde_json::from_str(&raw)?;
            if let (Some(row), Value::Object(fields)) = (row.as_object_mut(), fields) {
                row.extend(fields);
            }
            update_message(tx, thread, &row)?;
            Ok(Some(row))
        })
    }

    /// The quiet line in a bot's main chat that a hand-off was worked in another thread (pinned Node `postHandedLine`): none when
    /// a line there already opens `work`; folded into the last such line, with a count, when that one is from the same bot and the
    /// person wrote nothing since; else a new line. `line` makes the row from the count and threads a folded line remembers.
    /// Returns the row as it now stands and whether it was folded.
    pub(super) fn append_asked_line(
        &self,
        held: &WorkspaceLease,
        (main, from_bot, work): (&str, &str, &str),
        line: impl FnOnce(u64, Vec<String>) -> Value,
    ) -> io::Result<Option<(Value, bool)>> {
        const THREADS_KEPT: usize = 50;
        self.write(held, |tx| {
            let mut path = Vec::new();
            let mut at = active_leaf(tx, main)?;
            while let Some(id) = at {
                let Some(raw) = sql(tx
                    .query_row(
                        "SELECT json FROM messages WHERE thread_id = ?1 AND id = ?2",
                        params![main, id],
                        |row| row.get::<_, String>(0),
                    )
                    .optional())?
                else {
                    break;
                };
                let row: Value = serde_json::from_str(&raw)?;
                at = row["parentId"].as_str().map(str::to_owned);
                path.push(row);
            }
            path.reverse();
            let lines: Vec<usize> = (0..path.len())
                .filter(|at| path[*at]["askedBy"].is_object())
                .collect();
            if lines.iter().any(|at| {
                path[*at]["askedBy"]["threadIds"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id == work))
                    || path[*at]["threadRef"]["threadId"] == work
            }) {
                return Ok(None);
            }
            let set = |value: &Value| !(value.is_null() || *value == false);
            let person = |row: &Value| {
                row["role"] == "user"
                    && !set(&row["automated"])
                    && !set(&row["peerAsk"])
                    && !set(&row["aside"])
            };
            if let Some(last) = lines.last().copied()
                && path[last]["askedBy"]["botId"] == from_bot
                && !path[last + 1..].iter().any(person)
            {
                let was = &path[last]["askedBy"];
                let mut threads: Vec<String> = was["threadIds"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|id| id.as_str().map(str::to_owned))
                    .collect();
                threads.push(work.to_owned());
                let skip = threads.len().saturating_sub(THREADS_KEPT);
                threads.drain(..skip);
                let count = was["count"].as_u64().unwrap_or(1) + 1;
                let mut row = path[last].clone();
                if let (Some(row), Value::Object(fields)) =
                    (row.as_object_mut(), line(count, threads))
                {
                    row.extend(fields);
                }
                update_message(tx, main, &row)?;
                return Ok(Some((row, true)));
            }
            let id = uuid::Uuid::new_v4().to_string();
            let mut row = json!({
                "id": id, "at": now_ms()?, "parentId": active_leaf(tx, main)?, "role": "bot",
            });
            if let (Some(row), Value::Object(fields)) =
                (row.as_object_mut(), line(1, vec![work.to_owned()]))
            {
                row.extend(fields);
            }
            insert_live_summary(tx, main, &row)?;
            set_leaf(tx, main, &id)?;
            Ok(Some((row, false)))
        })
    }

    /// Marks the tool row `item` of a thread as failed with what the tool answered; the row as it now stands, or none.
    pub(super) fn fail_tool(
        &self,
        held: &WorkspaceLease,
        thread: &str,
        item: &str,
        output: &str,
    ) -> io::Result<Option<Value>> {
        self.write(held, |tx| {
            let Some(raw) = sql(tx
                .query_row(
                    "SELECT json FROM messages WHERE thread_id = ?1 AND json_extract(json, '$.tool.itemId') = ?2",
                    params![thread, item],
                    |row| row.get::<_, String>(0),
                )
                .optional())?
            else {
                return Ok(None);
            };
            let mut row: Value = serde_json::from_str(&raw)?;
            row["tool"]["ok"] = json!(false);
            row["tool"]["output"] = json!(output);
            update_message(tx, thread, &row)?;
            Ok(Some(row))
        })
    }

    /// Records how a tool row ended: `ok`, and what the tool answered when it did.
    pub(super) fn complete_tool(
        &self,
        held: &WorkspaceLease,
        (thread, turn, request): (&str, &str, &str),
        item: &str,
        done: (bool, Option<&str>),
    ) -> io::Result<Option<Value>> {
        self.write(held, |tx| {
            let Some(raw) = sql(tx
                .query_row(
                    "SELECT json FROM messages WHERE thread_id = ?1 AND json_extract(json, '$.tool.itemId') = ?2
                     AND json_extract(json, '$.turnId') = ?3
                     AND rowid >= (SELECT rowid FROM messages WHERE thread_id = ?1 AND id = ?4)",
                    params![thread, item, turn, request],
                    |row| row.get::<_, String>(0),
                )
                .optional())?
            else {
                return Ok(None);
            };
            let mut row: Value = serde_json::from_str(&raw)?;
            row["tool"]["ok"] = json!(done.0);
            if let Some(output) = done.1 {
                row["tool"]["output"] = json!(output);
            }
            update_message(tx, thread, &row)?;
            Ok(Some(row))
        })
    }

    /// Patches the details a running tool call reported late into its row; a null field is removed.
    pub(super) fn update_tool(
        &self,
        held: &WorkspaceLease,
        (thread, turn, request): (&str, &str, &str),
        item: &str,
        fields: &Value,
    ) -> io::Result<Option<Value>> {
        self.write(held, |tx| {
            let Some(raw) = sql(tx
                .query_row(
                    "SELECT json FROM messages WHERE thread_id = ?1 AND json_extract(json, '$.tool.itemId') = ?2
                     AND json_extract(json, '$.turnId') = ?3
                     AND rowid >= (SELECT rowid FROM messages WHERE thread_id = ?1 AND id = ?4)",
                    params![thread, item, turn, request],
                    |row| row.get::<_, String>(0),
                )
                .optional())?
            else {
                return Ok(None);
            };
            let mut row: Value = serde_json::from_str(&raw)?;
            if let Some(tool) = row["tool"].as_object_mut() {
                for (key, value) in fields.as_object().into_iter().flatten() {
                    if value.is_null() {
                        tool.remove(key);
                    } else {
                        tool.insert(key.clone(), value.clone());
                    }
                }
            }
            update_message(tx, thread, &row)?;
            Ok(Some(row))
        })
    }

    pub(super) fn append_greeting(
        &self,
        held: &WorkspaceLease,
        thread: &str,
        row: &Value,
    ) -> io::Result<()> {
        self.write(held, |tx| {
            insert_live_summary(tx, thread, row)?;
            set_leaf(tx, thread, row["id"].as_str().expect("greeting id"))
        })
    }

    pub(super) fn append_turn_row(
        &self,
        held: &WorkspaceLease,
        target: &super::turn_target::TurnTarget,
        turn: &str,
        user_id: &str,
        body: Value,
    ) -> io::Result<Value> {
        held.ensure_current()?;
        self.write(held, |tx| {
            let thread = &target.thread;
            pending_turn(tx, thread, turn, user_id, false)?;
            let id = uuid::Uuid::new_v4().to_string();
            let mut row = json!({
                "id": id, "at": now_ms()?, "parentId": active_leaf(tx, thread)?,
                "role": "bot", "turnId": turn, "requestMessageId": user_id,
            });
            if let (Some(row), Value::Object(body)) = (row.as_object_mut(), body) {
                row.extend(body);
                if row.get("turnId") == Some(&Value::Null) {
                    row.remove("turnId");
                }
            }
            insert_live_summary(tx, thread, &row)?;
            set_leaf(tx, thread, &id)?;
            Ok(row)
        })
    }

    pub(super) fn settle_permission_card(
        &self,
        held: &WorkspaceLease,
        thread: &str,
        row: &Value,
    ) -> io::Result<()> {
        held.ensure_current()?;
        self.write(held, |tx| update_message(tx, thread, row))
    }

    pub(super) fn ensure_pending_request(
        &self,
        held: &WorkspaceLease,
        thread: &str,
        user_id: &str,
    ) -> io::Result<()> {
        held.ensure_current()?;
        self.write(held, |tx| {
            require_pending_request(tx, thread, user_id).map(drop)
        })
    }

    pub(super) fn write<T>(
        &self,
        _held: &WorkspaceLease,
        write: impl FnOnce(&Connection) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut guard = self.db.lock().expect("message writer lock");
        if guard.is_none() {
            *guard = Some(Self::connect(&self.file)?);
        }
        let db = guard.as_mut().expect("connected message writer");
        let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
        let result = write(&tx)?;
        sql(tx.commit())?;
        Ok(result)
    }
}

pub(super) enum SendReceipt {
    Cancelled,
    Accepted(Value),
    Queued(QueuedSend),
    #[cfg(feature = "contract-fixture")]
    RoomQueued(RoomQueued),
    Unavailable,
    New,
}

pub(super) enum Anchor<'a> {
    Latest,
    Before(&'a str),
    Around(&'a str),
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Page {
    pub messages: Vec<Value>,
    pub has_more: bool,
    pub active_leaf_id: Option<String>,
}

impl Page {
    pub(super) fn active_branch(self) -> Vec<Value> {
        let mut messages: std::collections::HashMap<String, Value> = self
            .messages
            .into_iter()
            .filter_map(|message| Some((message["id"].as_str()?.to_owned(), message)))
            .collect();
        let mut current = self.active_leaf_id;
        let mut branch = Vec::new();
        while let Some(message) = current.and_then(|id| messages.remove(&id)) {
            current = message["parentId"].as_str().map(str::to_owned);
            branch.push(message);
        }
        branch.reverse();
        branch
    }

    pub(super) fn branch_since_fresh_start(self) -> Vec<Value> {
        let mut branch = self.active_branch();
        if let Some(divider) = branch.iter().rposition(|message| {
            message["kind"] == "compaction" && message["compaction"]["fresh"] == true
        }) {
            branch.drain(..=divider);
        }
        branch
    }

    fn claude_prompt_history(
        mut self,
        request_id: Option<&str>,
        bot_name: &str,
        rewound: bool,
        rebuild_bytes: usize,
    ) -> io::Result<TurnHistory> {
        if let Some(request_id) = request_id {
            let request = self.messages.iter().find(|row| row["id"] == request_id);
            let Some(request) = request.filter(|row| {
                self.active_leaf_id.as_deref() == Some(request_id)
                    && ((row["role"] == "user" && row["kind"] == "text")
                        || row["kind"] == "activity"
                        || (row["kind"] == "text" && row["roomRequest"]["phase"] == "request"))
                    && row["requestPending"] == true
                    && row["requestCancelled"] != true
            }) else {
                return Err(io::Error::other("lost live request ownership"));
            };
            self.active_leaf_id = request["parentId"].as_str().map(str::to_owned);
        }
        let mut history = TurnHistory {
            rewound,
            ..TurnHistory::default()
        };
        for message in self.branch_since_fresh_start() {
            let kind = message["kind"].as_str();
            if kind == Some("digest") {
                if let Some(text) = digest_prompt_line(&message, bot_name) {
                    history.transcript.push(TranscriptLine {
                        role: Role::Assistant,
                        text,
                    });
                }
                continue;
            }
            if matches!(kind, Some("widget" | "app"))
                || (kind == Some("compaction") && message["engineCompaction"] != true)
                || [
                    "roomRequest",
                    "peerAsk",
                    "peerPost",
                    "webhookPost",
                    "from",
                    "automation",
                    "replyToId",
                ]
                .iter()
                .any(|key| {
                    !message[*key].is_null()
                        && !handoff_line(&message)
                        && !handoff_request(&message)
                })
                || (message["attachments"]
                    .as_array()
                    .is_some_and(|items| !items.is_empty())
                    && !chips_only(&message))
            {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "structured Claude replay",
                ));
            }
            if kind == Some("text")
                && let Some(text) = message["text"].as_str()
            {
                let role = if message["role"] == "user" || handoff_request(&message) {
                    Role::User
                } else {
                    Role::Assistant
                };
                history.transcript.push(TranscriptLine {
                    role,
                    text: text.to_owned(),
                });
            }
        }
        history.bound_transcript(rebuild_bytes);
        Ok(history)
    }
}

/// Attachments that only show the chat what a hand-off carried or a bot attached: the replay holds the row's words, not the files
/// (pinned Node's `transcriptText` adds nothing for them).
fn chips_only(message: &Value) -> bool {
    handoff_line(message)
        || handoff_request(message)
        || (message["sentInTurn"].is_string() && message["text"].as_str().is_none_or(str::is_empty))
}

/// The request a teammate was handed opens its work thread and reads as what the person said there.
fn handoff_request(message: &Value) -> bool {
    message["kind"] == "text"
        && message["role"] == "bot"
        && message["roomRequest"]["phase"] == "request"
        && !message["from"].is_null()
}

/// A hand-off's rows in an activity line say what the conversation already holds; none of it enters a transcript.
fn handoff_line(message: &Value) -> bool {
    message["kind"] == "activity" && message["role"] == "bot"
}

fn digest_prompt_line(message: &Value, bot_name: &str) -> Option<String> {
    let digest = message["digest"].as_object()?;
    let field = |key: &str| digest.get(key).unwrap_or(&Value::Null);
    let entries = |key| field(key).as_array().into_iter().flatten();
    let mut parts = vec!["[digest]".to_owned()];
    if let Some(error) = field("error").as_str().filter(|value| !value.is_empty()) {
        parts.push(format!("turn failed: {error}"));
    }
    let tools: Vec<_> = entries("tools")
        .filter_map(|tool| {
            let name = tool["name"].as_str()?;
            let count = tool["count"].as_u64()?;
            let mut text = format!("{name} ×{count}");
            if let Some(failed) = tool["failed"].as_u64().filter(|count| *count > 0) {
                text.push_str(&format!(" ({failed} failed)"));
            }
            Some(text)
        })
        .collect();
    if tools.is_empty() {
        parts.push(
            if field("hookCoverage") == "none" {
                "no tool activity observed in this turn"
            } else {
                "no tool calls"
            }
            .into(),
        );
    } else {
        let mut text = format!("tools: {}", tools.join(", "));
        if let Some(dropped) = field("toolsDropped").as_u64().filter(|count| *count > 0) {
            text.push_str(&format!(" +{dropped} more"));
        }
        if field("hookCoverage") == "preview" {
            text.push_str(" (from tool previews)");
        }
        parts.push(text);
    }
    if let Some(files) = field("files").as_object() {
        let mut changes = Vec::new();
        for key in ["changed", "added", "deleted"] {
            let paths: Vec<_> = files
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            if !paths.is_empty() {
                changes.push(format!("{key} {}", paths.join(", ")));
            }
        }
        if let Some(count) = files
            .get("truncated")
            .and_then(Value::as_u64)
            .filter(|count| *count > 0)
        {
            changes.push(format!("+{count} more paths"));
        }
        if changes.is_empty() {
            parts.push("files: none changed".into());
        } else {
            parts.push(format!("files: {}", changes.join("; ")));
        }
    }
    let memory: Vec<_> = entries("memory")
        .filter_map(|change| {
            Some(format!(
                "{} {}",
                change["kind"].as_str()?,
                change["path"].as_str()?
            ))
        })
        .collect();
    if !memory.is_empty() {
        parts.push(format!("memory: {}", memory.join(", ")));
    }
    if let Some(count) = field("memoryDropped").as_u64().filter(|count| *count > 0) {
        parts.push(format!("+{count} more memory changes"));
    }
    if let Some(reply) = field("reply").as_str().filter(|value| !value.is_empty()) {
        parts.push(format!("reply: {reply}"));
    }
    let mut body = parts.join(" · ");
    const LIMIT: usize = 1_500;
    const MARKER: &str = " […]";
    if body.len() > LIMIT {
        body.truncate(body.floor_char_boundary(LIMIT - MARKER.len()));
        body.push_str(MARKER);
    }
    let body = body
        .strip_prefix("[digest]")?
        .split(omb_backend::js_data::is_whitespace)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let name = message["from"]["name"].as_str().unwrap_or(bot_name);
    Some(format!("[What {name} did in an earlier turn: {body}]"))
}

#[cfg(test)]
#[test]
fn replay_digest_renders_structured_activity_in_node_order() {
    let message = json!({
        "text": "cached text",
        "from": {"name": "Ops"},
        "digest": {
            "error": "try\nagain", "hookCoverage": "preview",
            "tools": [{"name": "Read", "count": 2, "failed": 1}], "toolsDropped": 3,
            "files": {"changed": ["a"], "added": ["b"], "deleted": [], "truncated": 1},
            "memory": [{"kind": "added", "path": "note"}], "memoryDropped": 2,
            "reply": "Ready."
        }
    });
    assert_eq!(
        digest_prompt_line(&message, "MausBot").as_deref(),
        Some(
            "[What Ops did in an earlier turn: · turn failed: try again · tools: Read ×2 (1 failed) +3 more (from tool previews) · files: changed a; added b; +1 more paths · memory: added note · +2 more memory changes · reply: Ready.]"
        )
    );
    if let Some(upstream) = std::env::var_os("OMB_VERIFY_UPSTREAM_SOURCE") {
        let cases = [
            message,
            json!({"digest": {"tools": [], "memory": [], "hookCoverage": "none"}}),
            json!({"digest": {"tools": [], "memory": [], "reply": "🎵".repeat(500)}}),
        ];
        let node = std::process::Command::new("node")
            .current_dir(upstream)
            .args([
                "--experimental-strip-types",
                "--input-type=module",
                "--eval",
                "import { digestPromptLine } from './server/digest.ts';
                 console.log(JSON.stringify(JSON.parse(process.argv[1]).map(
                     m => digestPromptLine(m.digest, m.from?.name ?? 'MausBot'))));",
                &serde_json::to_string(&cases).unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            node.status.success(),
            "{}",
            String::from_utf8_lossy(&node.stderr)
        );
        let expected: Vec<String> = serde_json::from_slice(&node.stdout).unwrap();
        let actual: Vec<_> = cases
            .iter()
            .map(|row| digest_prompt_line(row, "MausBot").unwrap())
            .collect();
        assert_eq!(actual, expected);
    }
}

#[cfg(test)]
#[test]
fn active_branch_follows_the_selected_leaf_instead_of_row_order() {
    let mut page = Page {
        messages: vec![
            json!({"id": "root"}),
            json!({"id": "prior"}),
            json!({"id": "abandoned", "parentId": "prior"}),
            json!({"id": "selected", "parentId": "prior"}),
            json!({"id": "later", "parentId": "abandoned"}),
        ],
        active_leaf_id: Some("selected".into()),
        ..Page::default()
    };
    normalize_parents(&mut page.messages, None);
    let branch = page.active_branch();
    let ids: Vec<_> = branch.iter().filter_map(|row| row["id"].as_str()).collect();
    assert_eq!(ids, ["root", "prior", "selected"]);
}

#[cfg(test)]
#[test]
fn replay_starts_after_the_latest_fresh_divider_on_the_selected_branch() {
    let page = Page {
        messages: vec![
            json!({"id": "root"}),
            json!({"id": "first", "parentId": "root", "kind": "compaction", "compaction": {"fresh": true}}),
            json!({"id": "older", "parentId": "first"}),
            json!({"id": "second", "parentId": "older", "kind": "compaction", "compaction": {"fresh": true}}),
            json!({"id": "selected", "parentId": "second", "role": "user", "kind": "text", "text": "Current<!--omb-citation-v1:a-->" }),
            json!({"id": "sibling", "parentId": "older", "kind": "compaction", "compaction": {"fresh": true}}),
        ],
        active_leaf_id: Some("selected".into()),
        ..Page::default()
    };
    let history = page
        .claude_prompt_history(None, "MausBot", true, 24_000)
        .unwrap();
    assert!(history.rewound);
    assert_eq!(history.transcript.len(), 1);
    assert_eq!(history.transcript[0].role, Role::User);
    assert_eq!(history.transcript[0].text, "Current");
}

#[derive(Clone, Copy)]
enum RowView {
    Page,
    Full,
}

/// The partial reply, the failure row, the notice row and the digest a failed turn left.
pub(super) type FailedTurn = (Option<Value>, Option<Value>, Option<Value>, Value);

impl History {
    pub(super) fn claude_prompt_history(
        &self,
        thread: &str,
        request_id: &str,
        bot_name: &str,
        rewound: bool,
        rebuild_bytes: usize,
    ) -> io::Result<TurnHistory> {
        reject_legacy_transcript(&self.directory, thread)?;
        let mut connection = self.database()?;
        let Some(db) = connection.as_mut() else {
            return Page::default().claude_prompt_history(
                Some(request_id),
                bot_name,
                rewound,
                rebuild_bytes,
            );
        };
        let tx = sql(db.transaction_with_behavior(TransactionBehavior::Deferred))?;
        let active_leaf_id = active_leaf(&tx, thread)?;
        let mut budget = MAX_PAGE_BYTES;
        let mut rows = read_rows(
            &tx,
            "AND id IN (
                WITH RECURSIVE edges AS (
                    SELECT id, CASE WHEN json_type(json, '$.parentId') IS NULL
                        THEN lag(id) OVER (ORDER BY rowid)
                        ELSE json_extract(json, '$.parentId') END AS parent
                    FROM messages WHERE thread_id = ?1
                ), ancestry(id) AS (
                    SELECT ?2 UNION SELECT edges.parent FROM edges JOIN ancestry ON edges.id = ancestry.id
                    WHERE edges.parent IS NOT NULL
                ) SELECT id FROM ancestry
             ) ORDER BY rowid",
            params![thread, active_leaf_id],
            MAX_PAGE_BYTES,
            &mut budget,
            RowView::Full,
        )?;
        normalize_parents(&mut rows.messages, None);
        self.quote_replies(&tx, thread, &mut rows.messages)?;
        Page {
            messages: rows.messages,
            active_leaf_id,
            has_more: false,
        }
        .claude_prompt_history(Some(request_id), bot_name, rewound, rebuild_bytes)
    }

    pub(super) fn stored_bot_receipt(
        &self,
        bot: &str,
        thread: &str,
        send_id: &str,
    ) -> io::Result<StoredReceipt> {
        let guard = self.database()?;
        match guard.as_ref() {
            Some(db) => read_stored_receipt(db, "bot", bot, thread, send_id),
            None => Ok(StoredReceipt::New),
        }
    }

    pub(super) fn open(lease: &WorkspaceLease) -> io::Result<Self> {
        let directory = lease.directory().to_owned();
        let database = open_reader(&directory)?;
        Ok(Self {
            directory,
            database: Mutex::new(database),
        })
    }

    fn database(&self) -> io::Result<MutexGuard<'_, Option<Connection>>> {
        let mut connection = self.database.lock().expect("message database lock");
        if connection.is_none() {
            *connection = open_reader(&self.directory)?;
        }
        Ok(connection)
    }

    pub(super) fn receipt(
        &self,
        bot: &str,
        thread: &str,
        send_id: &str,
    ) -> io::Result<SendReceipt> {
        let guard = self.database()?;
        let db = guard
            .as_ref()
            .ok_or_else(|| io::Error::other("messages database is absent"))?;
        read_receipt(db, ReceiptOwner::Bot(bot), thread, send_id)
    }

    pub(super) fn references_attachment(&self, name: &str) -> io::Result<bool> {
        let guard = self.database()?;
        let Some(db) = guard.as_ref() else {
            return Ok(false);
        };
        sql(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE instr(json, ?1) > 0)",
            [name],
            |row| row.get(0),
        ))
    }

    /// The rows of a conversation that can name a stored file: those that carry attachments, and the person's own lines.
    pub(super) fn rows_naming_files(&self, thread: &str) -> io::Result<Vec<Value>> {
        let guard = self.database()?;
        let Some(db) = guard.as_ref() else {
            return Ok(Vec::new());
        };
        let mut query = sql(db.prepare(
            "SELECT json FROM messages WHERE thread_id = ?1 AND json_valid(json) \
             AND (role = 'user' OR json_extract(json, '$.attachments') IS NOT NULL) ORDER BY at, rowid",
        ))?;
        let rows = sql(query.query_map([thread], |row| row.get::<_, String>(0)))?;
        let mut found = Vec::new();
        for raw in rows {
            if let Ok(row) = serde_json::from_str::<Value>(&sql(raw)?) {
                found.push(row);
            }
        }
        Ok(found)
    }

    pub(super) fn contains_message(&self, thread: &str, id: &str) -> io::Result<bool> {
        let guard = self.database()?;
        let Some(db) = guard.as_ref() else {
            return Ok(false);
        };
        sql(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE thread_id = ?1 AND id = ?2)",
            (thread, id),
            |row| row.get(0),
        ))
    }

    #[cfg(feature = "contract-fixture")]
    pub(super) fn open_approvals(&self) -> io::Result<Vec<(String, Value)>> {
        let guard = self.database()?;
        let Some(db) = guard.as_ref() else {
            return Ok(Vec::new());
        };
        let mut query = sql(db.prepare(
            "SELECT thread_id, json FROM messages WHERE kind = 'options' AND role = 'bot'
             AND json_valid(json)
             AND json_extract(json, '$.card.requestId') = 'fixture-tool-' || id
             AND json_extract(json, '$.card.answered') IS NULL",
        ))?;
        let rows = sql(query.query_map([], |row| {
            let thread: String = row.get(0)?;
            let raw: String = row.get(1)?;
            Ok((thread, raw))
        }))?;
        let mut approvals = Vec::new();
        for row in rows {
            let (thread, raw) = sql(row)?;
            let message: Value = serde_json::from_str(&raw).map_err(io::Error::other)?;
            approvals.push((thread, message));
        }
        Ok(approvals)
    }

    #[cfg(feature = "contract-fixture")]
    pub(super) fn latest_message_id(&self, thread: &str) -> io::Result<Option<String>> {
        let guard = self.database()?;
        let Some(db) = guard.as_ref() else {
            return Ok(None);
        };
        sql(db
            .query_row(
                "SELECT id FROM messages WHERE thread_id = ?1 ORDER BY at DESC, rowid DESC LIMIT 1",
                [thread],
                |row| row.get(0),
            )
            .optional())
        .map_err(io::Error::other)
    }

    #[cfg(feature = "contract-fixture")]
    pub(super) fn user_replied_after(
        &self,
        thread: &str,
        at: u64,
        reply_to: Option<&str>,
    ) -> io::Result<bool> {
        let guard = self.database()?;
        let Some(db) = guard.as_ref() else {
            return Ok(false);
        };
        let mut statement = sql(db.prepare(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE thread_id = ?1 AND role = 'user' AND at >= ?2
             AND json_extract(json, '$.peerAsk') IS NULL
             AND json_extract(json, '$.relayed') IS NULL
             AND json_extract(json, '$.via') IS NULL
             AND (?3 IS NULL OR json_extract(json, '$.replyToId') = ?3))",
        ))?;
        sql(statement.query_row((thread, at, reply_to), |row| row.get(0)))
    }

    fn message(&self, thread: &str, id: &str, limit: Option<usize>) -> io::Result<Option<Value>> {
        let guard = self.database()?;
        let db = guard
            .as_ref()
            .ok_or_else(|| io::Error::other("messages database is absent"))?;
        let record: Option<Option<String>> = sql(db
            .query_row(
                "SELECT CASE WHEN ?3 IS NULL OR length(CAST(json AS BLOB)) <= ?3 THEN json END
                   FROM messages WHERE thread_id = ?1 AND id = ?2",
                (thread, id, limit),
                |row| row.get(0),
            )
            .optional())?;
        match record {
            Some(Some(record)) => Ok(Some(serde_json::from_str(&record)?)),
            Some(None) => Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "message exceeds fixture budget",
            )),
            None => Ok(None),
        }
    }

    #[cfg(feature = "contract-fixture")]
    pub(super) fn append_turn(
        lease: &WorkspaceLease,
        thread: &str,
        text: &TurnText,
        send_id: Option<&str>,
        replies: &[String],
    ) -> io::Result<(Value, Vec<Value>)> {
        if replies.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "turn has no reply",
            ));
        }
        write_messages(lease, |tx| {
            let at = now_ms()?;
            let user = insert_request(tx, thread, text, send_id, at, false, None)?;
            let turn = uuid::Uuid::new_v4().to_string();
            let answers = insert_answers(tx, thread, &user, &turn, at, replies)?;
            Ok((user, answers))
        })
    }

    #[cfg(all(test, feature = "contract-fixture"))]
    pub(super) fn start_turn(
        lease: &WorkspaceLease,
        thread: &str,
        text: &TurnText,
        send_id: Option<&str>,
    ) -> io::Result<(Value, String)> {
        write_messages(lease, |tx| start_turn(tx, thread, text, send_id))
    }

    #[cfg(feature = "contract-fixture")]
    pub(super) fn start_bot_turn(
        lease: &WorkspaceLease,
        bot: &str,
        thread: &str,
        text: &TurnText,
        send_id: Option<&str>,
    ) -> io::Result<TurnStart> {
        write_messages(lease, |tx| start_bot_turn(tx, bot, thread, text, send_id))
    }

    #[cfg(feature = "contract-fixture")]
    pub(super) fn append_live_answer(
        lease: &WorkspaceLease,
        thread: &str,
        turn: &str,
        user_id: &str,
        reply: &str,
    ) -> io::Result<Value> {
        write_messages(lease, |tx| {
            append_live_answer(tx, thread, turn, user_id, reply, &new_reply_item_id())
        })
    }

    #[cfg(feature = "contract-fixture")]
    pub(super) fn open_fixture_approval(
        lease: &WorkspaceLease,
        thread: &str,
        turn: &str,
        user_id: &str,
    ) -> io::Result<Value> {
        write_messages(lease, |tx| {
            let id = uuid::Uuid::new_v4().to_string();
            let row = json!({
                "id": id, "at": now_ms()?, "parentId": active_leaf(tx, thread)?,
                "role": "bot", "kind": "options", "turnId": turn, "requestMessageId": user_id,
                "card": {
                    "title": "Approval needed", "subtitle": FIXTURE_APPROVAL_COMMAND,
                    "options": ["Allow", "Deny"], "requestId": format!("fixture-tool-{id}"),
                    "requestType": "permission", "tool": "Bash",
                },
            });
            insert_live_summary(tx, thread, &row)?;
            set_leaf(tx, thread, &id)?;
            Ok(row)
        })
    }

    #[cfg(feature = "contract-fixture")]
    pub(super) fn close_fixture_approval(
        lease: &WorkspaceLease,
        thread: &str,
        row: &Value,
    ) -> io::Result<()> {
        write_messages(lease, |tx| update_message(tx, thread, row))
    }

    #[cfg(feature = "contract-fixture")]
    pub(super) fn settle_turn(
        lease: &WorkspaceLease,
        thread: &str,
        bot: &str,
        turn: &str,
        user: Value,
        outcome: &LiveOutcome,
        queue_ids: &[String],
    ) -> io::Result<Settlement> {
        write_messages(lease, |tx| {
            settle_turn(tx, thread, bot, turn, user, outcome, queue_ids)
        })
    }

    pub(super) fn page(
        &self,
        thread: &str,
        limit: usize,
        anchor: Anchor<'_>,
    ) -> io::Result<Option<Page>> {
        let mut budget = MAX_PAGE_BYTES;
        self.page_with_budget(thread, limit, anchor, &mut budget)
    }

    pub(super) fn full(&self, thread: &str) -> io::Result<Page> {
        let mut budget = MAX_PAGE_BYTES;
        self.full_with_budget(thread, &mut budget)
    }

    pub(super) fn full_with_budget(&self, thread: &str, budget: &mut usize) -> io::Result<Page> {
        reject_legacy_transcript(&self.directory, thread)?;
        let mut connection = self.database()?;
        let Some(db) = connection.as_mut() else {
            return Ok(Page::default());
        };
        let tx = sql(db.transaction_with_behavior(TransactionBehavior::Deferred))?;
        let active_leaf_id = active_leaf(&tx, thread)?;
        let mut rows = read_rows(
            &tx,
            "ORDER BY rowid",
            [thread],
            MAX_PAGE_BYTES,
            budget,
            RowView::Full,
        )?;
        normalize_parents(&mut rows.messages, None);
        Ok(Page {
            messages: rows.messages,
            active_leaf_id,
            has_more: false,
        })
    }

    pub(super) fn page_with_budget(
        &self,
        thread: &str,
        limit: usize,
        anchor: Anchor<'_>,
        budget: &mut usize,
    ) -> io::Result<Option<Page>> {
        reject_legacy_transcript(&self.directory, thread)?;
        let mut connection = self.database()?;
        let Some(db) = connection.as_mut() else {
            return Ok(matches!(anchor, Anchor::Latest).then(|| Page {
                messages: Vec::new(),
                has_more: false,
                active_leaf_id: None,
            }));
        };
        let tx = sql(db.transaction_with_behavior(TransactionBehavior::Deferred))?;
        let active_leaf_id = active_leaf(&tx, thread)?;

        let cursor = match anchor {
            Anchor::Latest => None,
            Anchor::Before(id) | Anchor::Around(id) => {
                let Some(rowid) = sql(tx
                    .query_row(
                        "SELECT rowid FROM messages WHERE thread_id = ?1 AND id = ?2",
                        (thread, id),
                        |row| row.get::<_, i64>(0),
                    )
                    .optional())?
                else {
                    return Ok(None);
                };
                Some(rowid)
            }
        };
        let earlier = if let Some(cursor) = cursor {
            read_rows(
                &tx,
                "AND rowid < ?2 ORDER BY rowid DESC LIMIT ?3",
                params![thread, cursor, limit + 1],
                limit,
                budget,
                RowView::Page,
            )?
        } else {
            read_rows(
                &tx,
                "ORDER BY rowid DESC LIMIT ?2",
                params![thread, limit + 1],
                limit,
                budget,
                RowView::Page,
            )?
        };
        let mut messages = earlier.messages;
        messages.reverse();
        let preceding = earlier.extra_id;
        let mut has_more = preceding.is_some();

        if matches!(anchor, Anchor::Around(_)) {
            if limit == 0 {
                return Ok(Some(Page {
                    messages,
                    has_more: true,
                    active_leaf_id,
                }));
            }
            let pivot = messages.len();
            let later = read_rows(
                &tx,
                "AND rowid >= ?2 ORDER BY rowid LIMIT ?3",
                params![thread, cursor.expect("around cursor"), limit],
                limit,
                budget,
                RowView::Page,
            )?;
            messages.extend(later.messages);
            normalize_parents(&mut messages, preceding.as_deref());
            let start = pivot
                .saturating_sub((limit - 1) / 2)
                .min(messages.len().saturating_sub(limit));
            has_more |= start > 0;
            let stop = (start + limit).min(messages.len());
            messages.truncate(stop);
            messages.drain(..start);
        } else {
            normalize_parents(&mut messages, preceding.as_deref());
        }
        Ok(Some(Page {
            messages,
            has_more,
            active_leaf_id,
        }))
    }
}

fn require_pending_request(tx: &Connection, thread: &str, user_id: &str) -> io::Result<Value> {
    let leaf = active_leaf(tx, thread)?;
    let attached_since = || -> io::Result<bool> {
        let Some(leaf) = leaf.as_deref() else {
            return Ok(false);
        };
        let row = message_row(tx, thread, leaf)?;
        Ok(passed_over(&row)
            && before_interjections(tx, thread, row)?.is_some_and(|before| before["id"] == user_id))
    };
    if leaf.as_deref() != Some(user_id) && !attached_since()? {
        return Err(io::Error::other("lost live request ownership"));
    }
    pending_user(tx, thread, user_id, false)
}

fn pending_turn(
    tx: &Connection,
    thread: &str,
    turn: &str,
    user_id: &str,
    allow_cancelled: bool,
) -> io::Result<(Value, Option<Value>)> {
    let user = pending_user(tx, thread, user_id, allow_cancelled)?;
    let leaf =
        active_leaf(tx, thread)?.ok_or_else(|| io::Error::other("missing live turn leaf"))?;
    if leaf == user_id {
        return Ok((user, None));
    }
    let mut row = message_row(tx, thread, &leaf)?;
    if passed_over(&row) {
        let before = before_interjections(tx, thread, row)?
            .ok_or_else(|| io::Error::other("lost live reply ownership"))?;
        if before["id"] == user_id {
            return Ok((user, None));
        }
        row = before;
    }
    let owned = |row: &Value| row["turnId"] == turn && row["requestMessageId"] == user_id;
    if !owned(&row) {
        let leads_back = (row["kind"] == "activity" || row["kind"] == "options")
            && before_interjections(tx, thread, row.clone())?
                .is_some_and(|before| before["id"] == user_id || owned(&before));
        if !leads_back {
            return Err(io::Error::other("lost live reply ownership"));
        }
    }
    match row["kind"].as_str() {
        Some("text") => Ok((user, Some(row))),
        Some(kind)
            if kind == "activity"
                || kind == "options"
                    && matches!(
                        row["card"]["requestType"].as_str(),
                        Some("permission" | "question")
                    ) =>
        {
            let before = before_interjections(tx, thread, row)?;
            Ok((user, before.filter(|row| is_reply_of(row, turn))))
        }
        _ => Err(io::Error::other("lost live reply ownership")),
    }
}

fn message_row(tx: &Connection, thread: &str, id: &str) -> io::Result<Value> {
    let raw: String = sql(tx.query_row(
        "SELECT json FROM messages WHERE thread_id = ?1 AND id = ?2",
        params![thread, id],
        |row| row.get(0),
    ))?;
    Ok(serde_json::from_str(&raw)?)
}

/// A line that stands between a request and its reply without being either: a steer, or a file the bot attached during the turn
/// (pinned Node's `sentInTurn`, which never makes that turn's reply).
fn passed_over(row: &Value) -> bool {
    row["steered"] == true || row["sentInTurn"].is_string()
}

/// The row behind the cards, activity chips, steered messages and attached files that follow it.
fn before_interjections(
    tx: &Connection,
    thread: &str,
    mut row: Value,
) -> io::Result<Option<Value>> {
    while row["kind"] == "options" || row["kind"] == "activity" || passed_over(&row) {
        let Some(parent) = row["parentId"].as_str() else {
            return Ok(None);
        };
        row = message_row(tx, thread, parent)?;
    }
    Ok(Some(row))
}

fn steered_since(tx: &Connection, thread: &str, leaf: &str, user_id: &str) -> io::Result<bool> {
    let mut id = leaf.to_owned();
    while id != user_id {
        let row = message_row(tx, thread, &id)?;
        if row["steered"] == true {
            return Ok(true);
        }
        let Some(parent) = row["parentId"].as_str() else {
            return Ok(false);
        };
        id = parent.to_owned();
    }
    Ok(false)
}

fn is_reply_of(row: &Value, turn: &str) -> bool {
    row["turnId"] == turn && row["kind"] == "text"
}

fn pending_user(
    tx: &Connection,
    thread: &str,
    user_id: &str,
    allow_cancelled: bool,
) -> io::Result<Value> {
    let raw: String = sql(tx.query_row(
        "SELECT json FROM messages WHERE thread_id = ?1 AND id = ?2",
        params![thread, user_id],
        |row| row.get(0),
    ))?;
    let user: Value = serde_json::from_str(&raw)?;
    if user["requestPending"] != true || (!allow_cancelled && user["requestCancelled"] == true) {
        return Err(io::Error::other("live request is no longer pending"));
    }
    Ok(user)
}

fn active_leaf(tx: &Connection, thread: &str) -> io::Result<Option<String>> {
    let last = sql(tx
        .query_row(
            "SELECT id FROM messages WHERE thread_id = ?1 ORDER BY rowid DESC LIMIT 1",
            [thread],
            |row| row.get::<_, String>(0),
        )
        .optional())?;
    Ok(sql(tx
        .query_row(
            "SELECT active_leaf_id FROM thread_state WHERE thread_id = ?1",
            [thread],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional())?
    .flatten()
    .filter(|id| !id.is_empty())
    .or(last))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TurnUsage {
    pub input: u64,
    pub output: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_input: Option<u64>,
}

#[derive(Debug)]
pub(super) struct Completion {
    pub usage: Option<TurnUsage>,
    pub cost: Option<f64>,
    pub context_tokens: Option<u64>,
    pub context_window: Option<u64>,
    /// The digest lists the tools the turn's rows show, as Node does for an engine that gives only previews.
    pub previewed: bool,
}

/// Only a request a person wrote is marked cancelled; the line a hand-off or a wake writes as its request is not.
fn mark_cancelled(user: &mut Value) {
    if user["role"] == "user" {
        user["requestCancelled"] = json!(true);
    }
}

pub(super) enum LiveOutcome {
    Answered(Completion),
    Stopped,
    /// A stop that the engine answered with what it had spent and previewed.
    Interrupted(Completion),
    /// Another turn's stop ended this one, and it says nothing of it in its conversation.
    Cut,
}

pub(super) struct Settlement {
    pub user: Value,
    pub terminal: Option<Value>,
    pub stopped: Option<Value>,
    pub digest: Value,
    pub created_at: String,
}

enum ReceiptOwner<'a> {
    Bot(&'a str),
    #[cfg(feature = "contract-fixture")]
    Room(&'a str),
}

fn read_receipt(
    db: &Connection,
    owner: ReceiptOwner<'_>,
    thread: &str,
    send_id: &str,
) -> io::Result<SendReceipt> {
    let (kind, id) = match owner {
        ReceiptOwner::Bot(id) => ("bot", id),
        #[cfg(feature = "contract-fixture")]
        ReceiptOwner::Room(id) => ("channel", id),
    };
    Ok(match read_stored_receipt(db, kind, id, thread, send_id)? {
        StoredReceipt::Cancelled => SendReceipt::Cancelled,
        StoredReceipt::Accepted(row) => SendReceipt::Accepted(row),
        StoredReceipt::Followup(id, status, payload)
            if status == "pending" && matches!(owner, ReceiptOwner::Bot(_)) =>
        {
            match QueuedSend::from_payload(id, &payload)? {
                Some(queued) => SendReceipt::Queued(queued),
                None => SendReceipt::Unavailable,
            }
        }
        #[cfg(feature = "contract-fixture")]
        StoredReceipt::Followup(id, status, payload) if status == "pending" => {
            RoomQueued::decode(&id, &payload)
                .map_or(SendReceipt::Unavailable, SendReceipt::RoomQueued)
        }
        StoredReceipt::Followup(..) => SendReceipt::Unavailable,
        StoredReceipt::New => SendReceipt::New,
    })
}

pub(super) enum StoredReceipt {
    Cancelled,
    Accepted(Value),
    Followup(String, String, String),
    New,
}

pub(super) fn read_stored_receipt(
    db: &Connection,
    kind: &str,
    id: &str,
    thread: &str,
    send_id: &str,
) -> io::Result<StoredReceipt> {
    let queued: Option<(String, String, String)> = sql(db
        .query_row(
            "SELECT id, status, payload FROM chat_followups
         WHERE kind = ?4 AND owner_id = ?1 AND thread_id = ?2 AND send_id = ?3
         ORDER BY (status = 'cancelled') DESC, rowid LIMIT 1",
            (id, thread, send_id, kind),
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional())?;
    if queued
        .as_ref()
        .is_some_and(|(_, status, _)| status == "cancelled")
    {
        return Ok(StoredReceipt::Cancelled);
    }
    let record: Option<String> = sql(db
        .query_row(
            "SELECT json FROM messages WHERE thread_id = ?1 AND json_extract(json, '$.sendId') = ?2
         ORDER BY rowid LIMIT 1",
            (thread, send_id),
            |row| row.get(0),
        )
        .optional())?;
    if let Some(record) = record {
        return Ok(StoredReceipt::Accepted(serde_json::from_str(&record)?));
    }
    Ok(match queued {
        Some((id, status, payload)) => StoredReceipt::Followup(id, status, payload),
        None => StoredReceipt::New,
    })
}

fn write_messages<T>(
    lease: &WorkspaceLease,
    write: impl FnOnce(&Connection) -> io::Result<T>,
) -> io::Result<T> {
    let mut db = sql(Connection::open_with_flags(
        lease.directory().join("messages.db"),
        OpenFlags::SQLITE_OPEN_READ_WRITE,
    ))?;
    sql(db.busy_timeout(std::time::Duration::from_millis(250)))?;
    sql(db.pragma_update(None, "synchronous", "FULL"))?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let result = write(&tx)?;
    sql(tx.commit())?;
    Ok(result)
}

pub(super) enum TurnStart {
    Started(Value, String),
    Existing(StoredReceipt),
    ConflictingPayload,
    UnsettledStop,
}

fn start_bot_turn(
    tx: &Connection,
    bot: &str,
    thread: &str,
    text: &TurnText,
    send_id: Option<&str>,
) -> io::Result<TurnStart> {
    if let Some(send_id) = send_id {
        let receipt = read_stored_receipt(tx, "bot", bot, thread, send_id)?;
        if let StoredReceipt::Accepted(row) = &receipt
            && !text.matches_receipt(row)
        {
            return Ok(TurnStart::ConflictingPayload);
        }
        if !matches!(receipt, StoredReceipt::New) {
            return Ok(TurnStart::Existing(receipt));
        }
    }
    if stop::has_pending(tx, bot, thread)? {
        return Ok(TurnStart::UnsettledStop);
    }
    let (user, created_at) = start_turn(tx, thread, text, send_id)?;
    Ok(TurnStart::Started(user, created_at))
}

pub(super) fn start_turn(
    tx: &Connection,
    thread: &str,
    text: &TurnText,
    send_id: Option<&str>,
) -> io::Result<(Value, String)> {
    let at = now_ms()?;
    let user = insert_request(tx, thread, text, send_id, at, true, None)?;
    Ok((user, timestamp(tx, at)?))
}

pub(super) fn append_live_answer(
    tx: &Connection,
    thread: &str,
    turn: &str,
    user_id: &str,
    reply: &str,
    item_id: &str,
) -> io::Result<Value> {
    let at = now_ms()?;
    let parent =
        active_leaf(tx, thread)?.ok_or_else(|| io::Error::other("missing live request"))?;
    let row = new_answer(user_id, turn, &parent, at, reply, item_id);
    let id = row["id"].as_str().expect("new reply ID");
    insert_text(tx, thread, id, at, "bot", reply, &row)?;
    set_leaf(tx, thread, id)?;
    Ok(row)
}

pub(super) fn settle_turn(
    tx: &Connection,
    thread: &str,
    bot: &str,
    turn: &str,
    mut user: Value,
    outcome: &LiveOutcome,
    queue_ids: &[String],
) -> io::Result<Settlement> {
    let at = now_ms()?;
    let answered = matches!(outcome, LiveOutcome::Answered(_));
    let user_id = user["id"].as_str().expect("live request ID");
    let leaf =
        active_leaf(tx, thread)?.ok_or_else(|| io::Error::other("missing live turn leaf"))?;
    let reply = if leaf == user_id {
        None
    } else {
        let owned = |row: &Value| row["turnId"] == turn && row["requestMessageId"] == user_id;
        let row = message_row(tx, thread, &leaf)?;
        if !passed_over(&row)
            && row["kind"] != "activity"
            && row["kind"] != "options"
            && !owned(&row)
        {
            return Err(io::Error::other("lost live reply ownership"));
        }
        // A steer may be the newest row when no reply follows it, as long as it leads back here.
        let before = before_interjections(tx, thread, row)?
            .filter(|row| row["id"] == user_id || owned(row))
            .ok_or_else(|| io::Error::other("lost live reply ownership"))?;
        is_reply_of(&before, turn).then_some(before)
    };
    let terminal = reply
        .map(|mut row| {
            row["turnTerminal"] = json!(true);
            row["turnCompletedAt"] = json!(at);
            row["turnSucceeded"] = json!(answered);
            update_message(tx, thread, &row)?;
            Ok::<_, io::Error>(row)
        })
        .transpose()?;
    let stopped = match outcome {
        LiveOutcome::Answered(_) => {
            // Pinned Node settles only the newest request, so a steer leaves this one pending.
            if !steered_since(tx, thread, &leaf, user_id)? {
                user["requestPending"] = json!(false);
            }
            None
        }
        LiveOutcome::Cut => {
            mark_cancelled(&mut user);
            None
        }
        LiveOutcome::Stopped | LiveOutcome::Interrupted(_) => {
            mark_cancelled(&mut user);
            let stopped = json!({
                "id": uuid::Uuid::new_v4().to_string(), "at": at, "parentId": leaf, "role": "bot",
                "kind": "activity", "tool": { "name": "stopped: You stopped this.", "ok": true },
                "turnId": turn,
            });
            insert_live_summary(tx, thread, &stopped)?;
            Some(stopped)
        }
    };
    let parent = stopped
        .as_ref()
        .and_then(|row| row["id"].as_str())
        .unwrap_or(&leaf);
    let digest = append_plain_turn_digest(
        tx,
        (thread, bot, turn),
        &user,
        terminal.as_ref(),
        parent,
        PlainTurnDigest {
            at,
            succeeded: answered,
            error: None,
            completion: match outcome {
                LiveOutcome::Answered(completion) | LiveOutcome::Interrupted(completion) => {
                    Some(completion)
                }
                LiveOutcome::Stopped | LiveOutcome::Cut => None,
            },
        },
    )?;
    update_message(tx, thread, &user)?;
    for id in queue_ids {
        sql(tx.execute(
            "DELETE FROM chat_followups WHERE id = ?1 AND status = 'dispatching'",
            [id],
        ))?;
    }
    Ok(Settlement {
        user,
        terminal,
        stopped,
        digest,
        created_at: timestamp(tx, at)?,
    })
}

struct Previews {
    tools: Vec<Value>,
    calls: u64,
    dropped: usize,
}

impl Previews {
    fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    fn rendered(&self) -> String {
        let tools = self
            .tools
            .iter()
            .map(|tool| match tool["failed"].as_u64().unwrap_or(0) {
                0 => format!(
                    "{} ×{}",
                    tool["name"].as_str().unwrap_or_default(),
                    tool["count"]
                ),
                failed => format!(
                    "{} ×{} ({failed} failed)",
                    tool["name"].as_str().unwrap_or_default(),
                    tool["count"]
                ),
            })
            .collect::<Vec<_>>()
            .join(", ");
        match self.dropped {
            0 => tools,
            dropped => format!("{tools} +{dropped} more"),
        }
    }
}

/// `buildTurnDigest`'s tool list: the turn's tool rows grouped by identity, the commonest first.
fn previewed_tools(
    tx: &Connection,
    thread: &str,
    (turn, request): (&str, &str),
) -> io::Result<Previews> {
    let mut query = sql(tx.prepare(
        "SELECT json FROM messages WHERE thread_id = ?1 AND json_extract(json, '$.kind') = 'activity'
         AND json_extract(json, '$.turnId') = ?2 AND json_extract(json, '$.tool.itemId') IS NOT NULL
         AND rowid >= (SELECT rowid FROM messages WHERE thread_id = ?1 AND id = ?3) ORDER BY rowid",
    ))?;
    let rows = sql(query.query_map((thread, turn, request), |row| row.get::<_, String>(0)))?;
    let mut tools: Vec<Value> = Vec::new();
    for raw in rows {
        let row: Value = serde_json::from_str(&sql(raw)?)?;
        let name = row["tool"]["name"].as_str().unwrap_or_default();
        let identity = if name.contains(char::is_whitespace) || name.contains('/') {
            "shell"
        } else {
            name
        };
        let position = match tools.iter().position(|tool| tool["name"] == identity) {
            Some(position) => position,
            None => {
                tools.push(json!({"name": identity, "count": 0, "failed": 0}));
                tools.len() - 1
            }
        };
        let tool = &mut tools[position];
        tool["count"] = json!(tool["count"].as_u64().unwrap_or(0) + 1);
        if row["tool"]["ok"] == false {
            tool["failed"] = json!(tool["failed"].as_u64().unwrap_or(0) + 1);
        }
        if tool.get("sample").is_none()
            && let Some(summary) = row["tool"]["summary"]
                .as_str()
                .filter(|summary| !summary.is_empty())
        {
            tool["sample"] = json!(summary.split_whitespace().collect::<Vec<_>>().join(" "));
        }
    }
    tools.sort_by(|a, b| b["count"].as_u64().cmp(&a["count"].as_u64()));
    let calls = tools.iter().filter_map(|tool| tool["count"].as_u64()).sum();
    let dropped = tools.len().saturating_sub(8);
    tools.truncate(8);
    Ok(Previews {
        tools,
        calls,
        dropped,
    })
}

struct PlainTurnDigest<'a> {
    at: u64,
    succeeded: bool,
    error: Option<&'a str>,
    completion: Option<&'a Completion>,
}

/// Node's `failedTurnTool`: `facts` is what the engine's error event said about itself.
pub(in crate::workspace) fn failure_tool(public_cause: &str, facts: &Value) -> Value {
    let cause = if public_cause.encode_utf16().count() > 600 {
        let kept: Vec<u16> = public_cause.encode_utf16().take(599).collect();
        format!("{}…", String::from_utf16_lossy(&kept))
    } else {
        public_cause.to_owned()
    };
    let mut tool = json!({ "name": format!("error: {cause}"), "ok": false });
    for flag in ["setup", "terminal"] {
        if facts[flag] == true {
            tool[flag] = json!(true);
        }
    }
    if let Some(at) = facts["limitResetsAt"].as_u64().filter(|at| *at > 0) {
        tool["limitResetsAt"] = json!(at);
    }
    if public_cause == RESTART_INTERRUPTED {
        tool["nameCode"] = json!("chat.notice.restartInterrupted");
    }
    tool
}

fn append_plain_turn_digest(
    tx: &Connection,
    (thread, bot, turn): (&str, &str, &str),
    user: &Value,
    terminal: Option<&Value>,
    parent: &str,
    data: PlainTurnDigest<'_>,
) -> io::Result<Value> {
    let PlainTurnDigest {
        at,
        succeeded,
        error,
        completion,
    } = data;
    let reply = reply_excerpt(terminal.and_then(|row| row["text"].as_str()).unwrap_or(""));
    let previews = if completion.is_some_and(|completion| completion.previewed) {
        previewed_tools(tx, thread, (turn, user["id"].as_str().unwrap_or_default()))?
    } else {
        Previews {
            tools: Vec::new(),
            calls: 0,
            dropped: 0,
        }
    };
    let mut text = "[digest]".to_owned();
    if let Some(error) = error {
        text.push_str(" · turn failed: ");
        text.push_str(error);
    }
    if previews.is_empty() {
        text.push_str(" · no tool activity observed in this turn");
    } else {
        text.push_str(" · tools: ");
        text.push_str(&previews.rendered());
        text.push_str(" (from tool previews)");
    }
    if !reply.is_empty() {
        text.push_str(" · reply: ");
        text.push_str(&reply);
    }
    let digest_id = uuid::Uuid::new_v4().to_string();
    let mut digest = json!({
        "id": digest_id, "at": at, "parentId": parent, "role": "bot",
        "kind": "digest", "text": text, "turnId": turn, "turnSucceeded": succeeded,
        "digest": {
            "turnId": turn, "botId": bot, "threadId": thread, "at": at,
            "durationMs": at.saturating_sub(user["at"].as_u64().expect("request timestamp")),
            "tools": [], "toolCalls": 0, "memory": [], "reply": reply, "hookCoverage": "none",
        },
    });
    if !previews.is_empty() {
        digest["digest"]["tools"] = json!(previews.tools);
        digest["digest"]["toolCalls"] = json!(previews.calls);
        if previews.dropped > 0 {
            digest["digest"]["toolsDropped"] = json!(previews.dropped);
        }
        digest["digest"]["hookCoverage"] = json!("preview");
    }
    if terminal.is_some() || (error.is_none() && !previews.is_empty()) {
        digest["requestMessageId"] = user["id"].clone();
    }
    if let Some(error) = error {
        digest["digest"]["error"] = json!(error);
    }
    if let Some(completion) = completion
        && let Some(usage) = &completion.usage
    {
        let mut usage = serde_json::to_value(usage)?;
        usage["costUsd"] = json!(completion.cost);
        digest["digest"]["usage"] = usage;
    }
    insert_live_summary(tx, thread, &digest)?;
    set_leaf(tx, thread, &digest_id)?;
    Ok(digest)
}

fn set_leaf(tx: &Connection, thread: &str, id: &str) -> io::Result<()> {
    sql(tx.execute(
        "INSERT INTO thread_state (thread_id, active_leaf_id) VALUES (?1, ?2)
         ON CONFLICT (thread_id) DO UPDATE SET active_leaf_id=excluded.active_leaf_id",
        (thread, id),
    ))?;
    Ok(())
}

fn insert_request(
    tx: &Connection,
    thread: &str,
    text: &TurnText,
    send_id: Option<&str>,
    at: u64,
    pending: bool,
    queue_id: Option<&str>,
) -> io::Result<Value> {
    let leaf = active_leaf(tx, thread)?;
    let id = uuid::Uuid::new_v4().to_string();
    if let Some(line) = &text.line {
        let mut row = json!({"id": id, "at": at, "parentId": leaf, "role": "bot"});
        row.as_object_mut()
            .expect("row")
            .extend(line.as_object().cloned().unwrap_or_default());
        if pending {
            row["requestPending"] = json!(true);
        }
        match row["text"].as_str() {
            Some(words) => insert_text(tx, thread, &id, at, "bot", words, &row)?,
            None => insert_live_summary(tx, thread, &row)?,
        }
        set_leaf(tx, thread, &id)?;
        return Ok(row);
    }
    let mut user = json!({
        "id": id, "at": at, "parentId": leaf, "role": "user", "kind": "text", "text": text.text,
    });
    if let Some(key) = send_id {
        user["sendId"] = json!(key);
    }
    if let Some(queue_id) = queue_id {
        user["queueId"] = json!(queue_id);
    }
    if pending {
        user["requestPending"] = json!(true);
    }
    text.apply_to(&mut user);
    insert_text(tx, thread, &id, at, "user", &text.text, &user)?;
    set_leaf(tx, thread, &id)?;
    Ok(user)
}

#[cfg(feature = "contract-fixture")]
fn insert_answers(
    tx: &Connection,
    thread: &str,
    user: &Value,
    turn: &str,
    at: u64,
    replies: &[String],
) -> io::Result<Vec<Value>> {
    let user_id = user["id"].as_str().expect("new user message ID");
    let mut parent_id = user_id.to_owned();
    let mut answers = Vec::with_capacity(replies.len());
    for (index, reply) in replies.iter().enumerate() {
        let mut answer = new_answer(user_id, turn, &parent_id, at, reply, &new_reply_item_id());
        let id = answer["id"].as_str().expect("new reply ID").to_owned();
        if index + 1 == replies.len() {
            answer["turnTerminal"] = json!(true);
            answer["turnCompletedAt"] = json!(at);
            answer["turnSucceeded"] = json!(true);
        }
        insert_text(tx, thread, &id, at, "bot", reply, &answer)?;
        answers.push(answer);
        parent_id = id;
    }
    set_leaf(tx, thread, &parent_id)?;
    Ok(answers)
}

pub(super) fn new_reply_item_id() -> String {
    format!("text-{}", uuid::Uuid::new_v4())
}

/// An empty `item_id` is an engine that names none.
fn new_answer(user: &str, turn: &str, parent: &str, at: u64, reply: &str, item_id: &str) -> Value {
    let mut row = json!({
        "id": uuid::Uuid::new_v4().to_string(), "at": at, "parentId": parent,
        "role": "bot", "kind": "text", "text": reply, "turnId": turn,
        "itemId": item_id, "requestMessageId": user,
    });
    if item_id.is_empty()
        && let Some(row) = row.as_object_mut()
    {
        row.remove("itemId");
    }
    row
}

fn update_message(tx: &Connection, thread: &str, row: &Value) -> io::Result<()> {
    sql(tx.execute(
        "UPDATE messages SET json = ?3 WHERE thread_id = ?1 AND id = ?2",
        params![thread, row["id"].as_str(), row.to_string()],
    ))?;
    Ok(())
}

#[cfg(feature = "contract-fixture")]
fn recover_fixture_approvals(tx: &Connection) -> io::Result<bool> {
    let changed = sql(tx.execute(
        "UPDATE messages SET json = json_set(json, '$.card.answered', 'deny',
                                             '$.card.dismissed', json('true'))
         WHERE kind = 'options' AND role = 'bot' AND json_valid(json)
           AND json_extract(json, '$.card.requestId') = 'fixture-tool-' || id
           AND json_extract(json, '$.card.answered') IS NULL",
        [],
    ))?;
    Ok(changed != 0)
}

fn reply_excerpt(reply: &str) -> String {
    let mut units = 0;
    let mut sentence = String::new();
    let mut words = reply.split_whitespace().peekable();
    while let Some(word) = words.next() {
        for ch in word.chars() {
            units += ch.len_utf16();
            if units > 200 {
                return sentence;
            }
            sentence.push(ch);
        }
        if word.ends_with(['.', '!', '?']) || words.peek().is_none() {
            break;
        }
        if units == 200 {
            break;
        }
        // JavaScript's digest prefix includes a space at the truncation point.
        sentence.push(' ');
        units += 1;
    }
    sentence
}

fn insert_live_summary(tx: &Connection, thread: &str, row: &Value) -> io::Result<()> {
    let text = row["text"].as_str();
    sql(tx.execute(
        "INSERT INTO messages (thread_id, id, at, role, kind, text, json, search_text)
         VALUES (?1, ?2, ?3, 'bot', ?4, ?5, ?6, ?7)",
        params![
            thread,
            row["id"].as_str(),
            row["at"].as_u64(),
            row["kind"].as_str(),
            text,
            row.to_string(),
            text.and_then(search_text),
        ],
    ))?;
    Ok(())
}

fn insert_text(
    tx: &Connection,
    thread: &str,
    id: &str,
    at: u64,
    role: &str,
    text: &str,
    row: &Value,
) -> io::Result<()> {
    sql(tx.execute(
        "INSERT INTO messages (thread_id, id, at, role, kind, text, json, search_text)
         VALUES (?1, ?2, ?3, ?4, 'text', ?5, ?6, ?7)",
        params![
            thread,
            id,
            at,
            role,
            text,
            serde_json::to_string(row)?,
            search_text(text)
        ],
    ))?;
    Ok(())
}

fn search_text(text: &str) -> Option<String> {
    use std::sync::LazyLock;
    static CJK: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}ーｰﾞﾟ]$")
            .expect("CJK character class")
    });
    static WORD: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^[\p{L}\p{N}]$").expect("letter or number character class")
    });
    if text.is_ascii() {
        return None;
    }
    let mut indexed = String::new();
    let (mut left_cjk, mut left_word, mut saw_cjk) = (false, false, false);
    for ch in text.chars() {
        let mut buf = [0; 4];
        let current = ch.encode_utf8(&mut buf);
        let cjk = CJK.is_match(current);
        let word = WORD.is_match(current);
        if (left_cjk && word) || (left_word && cjk) {
            indexed.push('\u{200b}');
        }
        indexed.push(ch);
        left_cjk = cjk;
        left_word = word;
        saw_cjk |= cjk;
    }
    saw_cjk.then_some(indexed)
}

struct Batch {
    messages: Vec<Value>,
    extra_id: Option<String>,
}

fn within_message_budget(raw: &str, message: &Value) -> bool {
    raw.len() <= MAX_ROW_BYTES
        || (message["role"] == "user"
            && message["kind"] == "text"
            && DataContext::parse(message.get("dataContext"))
                .is_ok_and(|context| context.is_some())
            && serde_json::to_vec(&message["dataContext"])
                .is_ok_and(|context| raw.len() <= MAX_ROW_BYTES + context.len()))
}

fn read_rows(
    db: &Connection,
    clause: &str,
    params: impl rusqlite::Params,
    limit: usize,
    budget: &mut usize,
    view: RowView,
) -> io::Result<Batch> {
    let value = match view {
        RowView::Page => PAGE_ROWS,
        RowView::Full => "ELSE json END FROM messages WHERE thread_id = ?1",
    };
    let statement = format!(
        "SELECT id, CASE WHEN length(CAST(json AS BLOB)) > {MAX_PAGE_BYTES} THEN NULL
                          {value} {clause}"
    );
    let mut query = sql(db.prepare_cached(&statement))?;
    let mut rows = sql(query.query(params))?;
    let mut messages = Vec::with_capacity(limit.min(super::MESSAGE_PAGE_MAX));
    let mut extra_id = None;
    while let Some(row) = sql(rows.next())? {
        let id: String = sql(row.get(0))?;
        if messages.len() == limit {
            extra_id = Some(id);
            break;
        }
        let raw = sql(sql(row.get_ref(1))?.as_str())?;
        *budget = budget.checked_sub(raw.len()).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "transcript page exceeds fixture budget",
            )
        })?;
        let mut message: Value = serde_json::from_str(raw)?;
        if !within_message_budget(raw, &message) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "transcript page exceeds fixture budget",
            ));
        }
        if message["id"] != id {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid stored message ID",
            ));
        }
        if matches!(view, RowView::Page)
            && message["kind"] == "activity"
            && ["relay", "roomRequest", "comm", "threadRef"]
                .iter()
                .all(|key| message[key].is_null())
            && let Some(output) = message["tool"]["output"].as_str()
        {
            let mut chars = 0;
            let mut end = 0;
            for character in output.chars() {
                chars += character.len_utf16();
                if chars > 1000 {
                    break;
                }
                end += character.len_utf8();
            }
            if end < output.len() {
                message["tool"]["output"] = json!(&output[..end]);
                message["tool"]["clipped"] = json!(true);
            }
        }
        messages.push(message);
    }
    Ok(Batch { messages, extra_id })
}

fn normalize_parents<'a>(messages: &'a mut [Value], mut previous: Option<&'a str>) {
    for message in messages {
        if message.get("parentId").is_none() {
            message["parentId"] = json!(previous);
        }
        previous = message["id"].as_str();
    }
}

fn reject_legacy_transcript(directory: &Path, thread: &str) -> io::Result<()> {
    if exists(&directory.join(format!("messages-{thread}.json")))? {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "legacy transcript file",
        ));
    }
    Ok(())
}

pub(in crate::workspace) fn open_reader(directory: &Path) -> io::Result<Option<Connection>> {
    let file = directory.join("messages.db");
    if !exists(&file)? {
        return Ok(None);
    }
    if exists(&directory.join("messages.db-journal"))? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "messages.db has a rollback journal",
        ));
    }
    let db = sql(Connection::open_with_flags(
        file,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    ))?;
    sql(db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true))?;
    sql(db.pragma_update(None, "query_only", true))?;
    Ok(Some(db))
}

pub(super) fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[derive(Clone)]
struct Reads {
    app: FixtureRouter,
    history: Arc<History>,
    lease: Arc<LeaseMutex<WorkspaceLease>>,
    slots: ReadSlots,
    asset_slots: ReadSlots,
    link: Arc<bot_link_sync::Live>,
    moves: Arc<omb_backend::cloud_send::moves::Moves>,
}

const READ_QUEUE_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

#[derive(Clone)]
pub(super) struct ReadSlots {
    running: Arc<Semaphore>,
    waiting: Arc<Semaphore>,
}

impl ReadSlots {
    pub(super) fn new(running: usize, waiting: usize) -> Self {
        Self {
            running: Arc::new(Semaphore::new(running)),
            waiting: Arc::new(Semaphore::new(waiting)),
        }
    }

    pub(super) async fn acquire(&self) -> Option<OwnedSemaphorePermit> {
        if let Ok(permit) = self.running.clone().try_acquire_owned() {
            return Some(permit);
        }
        let _waiting = self.waiting.clone().try_acquire_owned().ok()?;
        tokio::time::timeout(READ_QUEUE_WAIT, self.running.clone().acquire_owned())
            .await
            .ok()?
            .ok()
    }
}

pub(super) fn router(
    app: FixtureRouter,
    history: Arc<History>,
    lease: Arc<LeaseMutex<WorkspaceLease>>,
) -> Router {
    move_state::sweep_lapsed(
        app.desktop.clone(),
        app.workspace.clone(),
        Arc::downgrade(&lease),
    );
    let reads = Reads {
        app,
        history,
        lease,
        slots: ReadSlots::new(2, 64),
        asset_slots: ReadSlots::new(2, 16),
        link: Arc::default(),
        moves: Arc::default(),
    };
    reads.app.workspace.runs.bind_reads(reads.clone());
    reads.app.workspace.coordinator.bind_reads(&reads);
    bot_link_dial::resume(&reads);
    Router::new()
        .route("/api/bots/{id}", get(bot))
        .route(
            "/api/bot-moves/{id}/size",
            axum::routing::any(move_size::get),
        )
        .route("/api/bot-moves/{id}", axum::routing::any(move_state::serve))
        .route("/api/cloud-send", axum::routing::any(cloud_send::serve))
        .route("/api/cloud-send/", axum::routing::any(cloud_send::serve))
        .route(
            "/api/cloud-send/{*rest}",
            axum::routing::any(cloud_send::serve),
        )
        .route("/api/move/freeze", axum::routing::any(cloud_send::serve))
        .route("/api/bot-link", axum::routing::any(bot_link_local::serve))
        .route(
            "/api/bot-link/{*rest}",
            axum::routing::any(bot_link_local::serve),
        )
        .route("/api/notifications", get(notifications::feed))
        .route("/api/groups/{id}/threads/summary", get(room_summary::get))
        .route("/api/threads/{id}/goals", get(goals::get))
        .route("/api/threads/{id}/export", get(export::get))
        .route("/api/threads/{id}/messages", get(messages))
        .route("/api/threads/{id}/messages/{message_id}/image", get(image))
        .route("/api/threads/{id}/messages/{message_id}/tool", get(tool))
        .route(
            "/api/threads/{id}/messages/{message_id}/file",
            axum::routing::post(message_file::post).get(message_file::get),
        )
        .with_state(reads)
}

fn error(status: StatusCode, message: &'static str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

#[derive(Deserialize)]
struct MessageQuery {
    limit: Option<String>,
    before: Option<String>,
    around: Option<String>,
}

#[derive(Deserialize)]
struct BotQuery {
    messages: Option<String>,
}

fn projected_bot<'a>(snapshot: &'a super::Snapshot, id: &str) -> Option<&'a Value> {
    snapshot["bots"]
        .as_array()
        .expect("projected bots")
        .iter()
        .find(|bot| bot["id"] == id)
}

async fn bot(
    State(reads): State<Reads>,
    RoutePath(id): RoutePath<String>,
    headers: HeaderMap,
    Query(query): Query<BotQuery>,
    companion: Option<axum::Extension<super::CompanionRead>>,
) -> Response {
    let not_found = || error(StatusCode::NOT_FOUND, "no such bot");
    let grant = match super::workspace_reader(&reads.app, &headers, companion) {
        Ok(grant) if !grant.companion() => grant,
        Ok(_) => return not_found(),
        Err(refusal) => return *refusal,
    };
    let (thread, limit) = {
        let state = reads.app.workspace.state.lock().expect("workspace lock");
        if !grant.visibility(&state.snapshot).bot(&id) {
            return not_found();
        }
        let Some(bot) = projected_bot(&state.snapshot, &id) else {
            return not_found();
        };
        let limit = match query.messages.as_deref().map(message_limit) {
            Some(None) => {
                return error(
                    StatusCode::BAD_REQUEST,
                    "messages must be a non-negative whole number",
                );
            }
            Some(Some(limit)) => Some(limit),
            None => None,
        };
        if bot["threadId"]
            .as_str()
            .is_some_and(|thread| !grant.visibility(&state.snapshot).thread(thread))
        {
            let mut bot = bot.clone();
            grant.visibility(&state.snapshot).narrow_bot(&mut bot);
            return grant.response(Json(json!({"bot":bot})).into_response());
        }
        if let Some(limit) = limit.filter(|&n| n <= super::SNAPSHOT_TAIL) {
            let mut bot = super::snapshot_cache::limit_messages(bot, limit);
            grant.visibility(&state.snapshot).narrow_bot(&mut bot);
            drop(state);
            return grant.response(Json(json!({ "bot": bot })).into_response());
        }
        (
            bot["threadId"]
                .as_str()
                .expect("projected thread")
                .to_owned(),
            limit,
        )
    };
    let Some(permit) = reads.slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let failed = || {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "couldn't read that conversation",
        )
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let result = match limit {
            Some(limit) => reads
                .history
                .page(&thread, limit, Anchor::Latest)
                .map(|page| page.expect("latest page")),
            None => reads.history.full(&thread),
        };
        let Ok(page) = result else {
            return failed();
        };
        let active_leaf = json!(page.active_leaf_id);
        let mut bot = {
            let state = reads.app.workspace.state.lock().expect("workspace lock");
            if !grant.visibility(&state.snapshot).bot(&id) {
                return not_found();
            }
            let Some(bot) = projected_bot(&state.snapshot, &id) else {
                return not_found();
            };
            let cached = bot["messages"].as_array().expect("projected messages");
            if bot["threadId"] != thread
                || bot["activeLeafId"] != active_leaf
                || cached.last().map(|row| &row["id"]) != page.messages.last().map(|row| &row["id"])
            {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            super::snapshot_cache::limit_messages(bot, 0)
        };
        bot["messages"] = Value::Array(page.messages);
        if limit.is_some() {
            bot["hasMore"] = json!(page.has_more);
        } else {
            bot.as_object_mut()
                .expect("projected bot")
                .remove("hasMore");
        }
        {
            let state = reads.app.workspace.state.lock().expect("workspace lock");
            let visible = grant.visibility(&state.snapshot);
            if !visible.bot(&id) {
                return not_found();
            }
            visible.narrow_bot(&mut bot);
        }
        grant.response(Json(json!({ "bot": bot })).into_response())
    })
    .await
    .unwrap_or_else(|_| failed())
}

fn known_thread(reads: &Reads, thread: &str) -> bool {
    let state = reads.app.workspace.state.lock().expect("workspace lock");
    ["bots", "groups"]
        .into_iter()
        .flat_map(|owners| {
            state.snapshot[owners]
                .as_array()
                .expect("validated conversation owners")
        })
        .any(|owner| {
            owner["threadId"] == thread
                || owner["tasks"]
                    .as_array()
                    .is_some_and(|tasks| tasks.iter().any(|task| task["threadId"] == thread))
        })
}

fn image_asset(message: &Value) -> Option<(HeaderValue, Vec<u8>)> {
    if message["kind"] != "screen" {
        return None;
    }
    let encoded = message.get("png")?.as_str()?;
    if encoded.is_empty() {
        return None;
    }
    let bytes = BASE64.decode(encoded).ok()?;
    let mime = message
        .get("mime")
        .and_then(Value::as_str)
        .unwrap_or("image/png");
    Some((mime.parse().ok()?, bytes))
}

fn full_tool_output(mut message: Value) -> Option<Value> {
    message.get_mut("tool")?.as_object_mut()?.remove("output")
}

#[derive(Serialize)]
struct ToolOutput {
    output: Value,
}

async fn messages(
    State(reads): State<Reads>,
    RoutePath(thread): RoutePath<String>,
    headers: HeaderMap,
    Query(query): Query<MessageQuery>,
    companion: Option<axum::Extension<super::CompanionRead>>,
) -> Response {
    let peer = match super::workspace_reader(&reads.app, &headers, companion) {
        Ok(peer) => peer,
        Err(refusal) => return *refusal,
    };
    if !known_thread(&reads, &thread)
        || !peer
            .visibility(
                &reads
                    .app
                    .workspace
                    .state
                    .lock()
                    .expect("workspace lock")
                    .snapshot,
            )
            .thread(&thread)
    {
        return error(StatusCode::NOT_FOUND, "no such conversation");
    }
    let limit = match query.limit.as_deref().map(message_limit) {
        None => 50,
        Some(Some(limit)) => limit,
        Some(None) => {
            return error(
                StatusCode::BAD_REQUEST,
                "limit must be a non-negative whole number",
            );
        }
    };
    let before = query.before.filter(|value| !value.is_empty());
    let around = query.around.filter(|value| !value.is_empty());
    if before.is_some() && around.is_some() {
        return error(
            StatusCode::BAD_REQUEST,
            "before and around cannot be combined",
        );
    }
    let Some(permit) = reads.slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let _lease = reads.lease;
        let anchor = if let Some(id) = &around {
            Anchor::Around(id)
        } else if let Some(id) = &before {
            Anchor::Before(id)
        } else {
            Anchor::Latest
        };
        match reads.history.page(&thread, limit, anchor) {
            Ok(Some(mut page)) => {
                if peer.companion() {
                    page.messages.iter_mut().for_each(super::scrub);
                }
                if !peer
                    .visibility(
                        &reads
                            .app
                            .workspace
                            .state
                            .lock()
                            .expect("workspace lock")
                            .snapshot,
                    )
                    .thread(&thread)
                {
                    return error(StatusCode::NOT_FOUND, "no such conversation");
                }
                peer.response(Json(page).into_response())
            }
            Ok(None) => error(StatusCode::NOT_FOUND, "no such message"),
            Err(e) if e.kind() == io::ErrorKind::Unsupported => {
                StatusCode::NOT_IMPLEMENTED.into_response()
            }
            Err(_) => error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "couldn't read that conversation",
            ),
        }
    })
    .await
    .unwrap_or_else(|_| {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "couldn't read that conversation",
        )
    })
}

#[derive(Clone, Copy)]
enum MessageAsset {
    Image,
    Tool,
}

impl MessageAsset {
    fn missing(self) -> Response {
        let message = match self {
            Self::Image => "no image on that message",
            Self::Tool => "no tool output on that message",
        };
        error(StatusCode::NOT_FOUND, message)
    }

    fn missing_thread(self) -> Response {
        match self {
            Self::Image => error(StatusCode::NOT_FOUND, "no such conversation"),
            Self::Tool => (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "error": "no such conversation",
                    "errorKey": "serverError.chat.missingConversation",
                })),
            )
                .into_response(),
        }
    }

    fn response(
        self,
        row: Value,
        peer: super::FixturePeer,
        permit: OwnedSemaphorePermit,
    ) -> Response {
        let (mime, bytes) = match self {
            Self::Image => match image_asset(&row) {
                Some(image) => image,
                None => return self.missing(),
            },
            Self::Tool => {
                let Some(mut output) = full_tool_output(row) else {
                    return self.missing();
                };
                if matches!(peer, super::FixturePeer::Companion) {
                    super::scrub(&mut output);
                }
                let Ok(bytes) = serde_json::to_vec(&ToolOutput { output }) else {
                    return error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "couldn't read that conversation",
                    );
                };
                (HeaderValue::from_static("application/json"), bytes)
            }
        };
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, mime);
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(bytes.len()));
        if matches!(self, Self::Image) {
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
        }

        let body = futures_util::stream::unfold(
            (Bytes::from(bytes), permit),
            |(mut remaining, permit)| async move {
                (!remaining.is_empty()).then(|| {
                    let chunk = remaining.split_to(remaining.len().min(64 * 1024));
                    (Ok::<_, Infallible>(chunk), (remaining, permit))
                })
            },
        );
        (headers, Body::from_stream(body)).into_response()
    }
}

async fn image(
    State(reads): State<Reads>,
    RoutePath(ids): RoutePath<(String, String)>,
    headers: HeaderMap,
    companion: Option<axum::Extension<super::CompanionRead>>,
) -> Response {
    read_asset(reads, ids, headers, companion, MessageAsset::Image).await
}

async fn tool(
    State(reads): State<Reads>,
    RoutePath(ids): RoutePath<(String, String)>,
    headers: HeaderMap,
    companion: Option<axum::Extension<super::CompanionRead>>,
) -> Response {
    read_asset(reads, ids, headers, companion, MessageAsset::Tool).await
}

async fn read_asset(
    reads: Reads,
    (thread, message_id): (String, String),
    headers: HeaderMap,
    companion: Option<axum::Extension<super::CompanionRead>>,
    asset: MessageAsset,
) -> Response {
    let peer = match super::workspace_reader(&reads.app, &headers, companion) {
        Ok(peer) => peer,
        Err(refusal) => return *refusal,
    };
    if !known_thread(&reads, &thread)
        || !peer
            .visibility(
                &reads
                    .app
                    .workspace
                    .state
                    .lock()
                    .expect("workspace lock")
                    .snapshot,
            )
            .thread(&thread)
    {
        return asset.missing_thread();
    }
    let Some(permit) = reads.asset_slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    tokio::task::spawn_blocking(move || {
        let _lease = reads.lease;
        let limit = peer.companion().then_some(MAX_PAGE_BYTES);
        match reads.history.message(&thread, &message_id, limit) {
            Ok(Some(row)) => {
                if !peer
                    .visibility(
                        &reads
                            .app
                            .workspace
                            .state
                            .lock()
                            .expect("workspace lock")
                            .snapshot,
                    )
                    .thread(&thread)
                {
                    return asset.missing_thread();
                }
                let wire_peer = if peer.companion() {
                    super::FixturePeer::Companion
                } else {
                    super::FixturePeer::Local
                };
                peer.response(asset.response(row, wire_peer, permit))
            }
            Ok(None) => asset.missing(),
            Err(reason) if reason.kind() == io::ErrorKind::FileTooLarge => error(
                StatusCode::BAD_GATEWAY,
                "the response from OpenMausBot was too large",
            ),
            Err(_) => error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "couldn't read that conversation",
            ),
        }
    })
    .await
    .unwrap_or_else(|_| {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "couldn't read that conversation",
        )
    })
}

fn sql<T, E: std::error::Error + Send + Sync + 'static>(value: Result<T, E>) -> io::Result<T> {
    value.map_err(io::Error::other)
}

#[cfg(all(test, feature = "contract-fixture"))]
mod model_tests;

#[cfg(all(test, feature = "contract-fixture"))]
mod tests {
    use super::*;

    #[test]
    fn first_turn_initializes_private_history_and_existing_reader_reopens() -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir()?;
        let lease = WorkspaceLease::acquire(dir.path())?;
        let history = History::open(&lease)?;
        let file = lease.directory().join("messages.db");
        let writer = MessageWriter {
            file: file.clone(),
            db: Mutex::new(None),
        };
        let text = "first request".into();
        let send = || writer.start_bot_turn(&lease, "bot", "thread", &text, Some("first-send-id"));
        let orphan = dir.path().join("messages.db-wal");
        fs::write(&orphan, b"orphaned WAL")?;
        assert_eq!(send().err().unwrap().kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(&orphan)?, b"orphaned WAL");
        assert!(!exists(&file)?);
        fs::remove_file(orphan)?;

        let legacy = lease.directory().join("messages-thread.json");
        fs::write(&legacy, b"[]")?;
        assert_eq!(send().err().unwrap().kind(), io::ErrorKind::Unsupported);
        assert_eq!(
            history.full("thread").err().unwrap().kind(),
            io::ErrorKind::Unsupported
        );
        assert!(!exists(&file)?);
        fs::remove_file(legacy)?;

        let TurnStart::Started(user, _) = send()? else {
            panic!("expected a first request");
        };
        assert_eq!(fs::metadata(&file)?.permissions().mode() & 0o777, 0o600);
        let page = history.full("thread")?;
        assert_eq!(page.active_leaf_id.as_deref(), user["id"].as_str());
        assert_eq!(page.messages.as_slice(), std::slice::from_ref(&user));
        assert!(
            matches!(history.stored_bot_receipt("bot", "thread", "first-send-id")?,
            StoredReceipt::Accepted(row) if row == user)
        );
        let legacy = lease.directory().join("messages-existing.json");
        fs::write(&legacy, br#"[{"text":"preexisting"}]"#)?;
        let other_send = writer.start_bot_turn(&lease, "bot", "existing", &text, None);
        assert_eq!(other_send.err().unwrap().kind(), io::ErrorKind::Unsupported);
        assert_eq!(fs::read(&legacy)?, br#"[{"text":"preexisting"}]"#);
        fs::remove_file(legacy)?;
        assert!(history.full("existing")?.messages.is_empty());
        assert!(fs::read_dir(lease.directory())?.all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".messages-db-")
        }));
        fs::rename(&file, file.with_extension("moved"))?;
        assert_eq!(send().err().unwrap().kind(), io::ErrorKind::NotFound);
        assert!(!exists(&file)?);
        Ok(())
    }
    use serde_json::Map;

    #[test]
    fn closing_history_preserves_the_database_and_pending_wal() -> io::Result<()> {
        let source = tempfile::tempdir()?;
        let db = sql(Connection::open(source.path().join("messages.db")))?;
        sql(db.execute_batch(
            "PRAGMA journal_mode=WAL; CREATE TABLE sample(value); INSERT INTO sample VALUES (7)",
        ))?;
        let names = ["messages.db", "messages.db-wal"];
        let before = [
            fs::read(source.path().join(names[0]))?,
            fs::read(source.path().join(names[1]))?,
        ];
        let workspace = tempfile::tempdir()?;
        for (name, bytes) in names.into_iter().zip(&before) {
            fs::write(workspace.path().join(name), bytes)?;
        }
        let lease = WorkspaceLease::acquire(workspace.path())?;
        let history = History::open(&lease)?;
        {
            let guard = history.database.lock().unwrap();
            let db = guard.as_ref().unwrap();
            assert_eq!(
                sql(db.query_row("SELECT value FROM sample", [], |row| row.get::<_, i32>(0)))?,
                7
            );
        }
        drop(history);
        for (name, bytes) in names.into_iter().zip(before) {
            assert!(
                fs::read(workspace.path().join(name))? == bytes,
                "{name} changed"
            );
        }
        Ok(())
    }

    #[test]
    fn whole_transcript_charges_inline_assets_against_its_budget() -> io::Result<()> {
        let db = sql(Connection::open_in_memory())?;
        sql(db.execute_batch(
            "CREATE TABLE messages(thread_id TEXT, id TEXT, kind TEXT, json TEXT)",
        ))?;
        for id in 0..5 {
            let id = id.to_string();
            let body = json!({ "id": id, "kind": "screen", "png": "a".repeat(225 * 1024) });
            sql(db.execute(
                "INSERT INTO messages VALUES ('thread', ?1, 'screen', ?2)",
                params![id, body.to_string()],
            ))?;
        }
        let read = |view| {
            let mut budget = MAX_PAGE_BYTES;
            read_rows(&db, "ORDER BY rowid", ["thread"], 5, &mut budget, view)
        };
        assert!(read(RowView::Full).is_err());
        assert_eq!(read(RowView::Page)?.messages.len(), 5);
        Ok(())
    }

    #[test]
    fn limit_spellings_match_the_upstream_page_size() {
        // Mirrors the differential's transcript paging matrix and the
        // upstream pageSize oracle: integers cap at 200, 0 pages empty,
        // and anything else fails the same way Number() does.
        for (raw, expected) in [
            ("", Some(0)),
            ("   ", Some(0)),
            ("0", Some(0)),
            ("2", Some(2)),
            ("  3  ", Some(3)),
            ("+2", Some(2)),
            ("2.0", Some(2)),
            ("1e1", Some(10)),
            ("200", Some(200)),
            ("201", Some(200)),
            ("1000", Some(200)),
            ("0x2", Some(2)),
            ("0X2", Some(2)),
            ("  0x2  ", Some(2)),
            ("0o17", Some(15)),
            ("0b101", Some(5)),
        ] {
            assert_eq!(message_limit(raw), expected, "{raw:?}");
        }
        for raw in [
            "-1",
            "2.5",
            "abc",
            "12abc",
            "1_0",
            "0x",
            "0b2",
            "Infinity",
            "٣",
            "-\u{200b}2",
        ] {
            assert_eq!(message_limit(raw), None, "{raw:?}");
        }
    }

    #[test]
    fn search_text_matches_the_upstream_cjk_index() {
        // Vectors verified against the upstream cjkSearchText oracle: ASCII
        // or CJK-free text stays unindexed, otherwise a mark splits every
        // CJK-to-word boundary the same way FTS5 tokenizes it.
        const MARK: &str = "\u{200b}";
        for raw in ["hello", "café", "🧪test", "", "   "] {
            assert_eq!(search_text(raw), None, "{raw:?}");
        }
        for (raw, expected) in [
            ("猫", "猫"),
            ("hello猫world", ["hello", "猫", "world"].join(MARK).as_str()),
        ] {
            assert_eq!(search_text(raw).as_deref(), Some(expected), "{raw:?}");
        }
        assert_eq!(
            search_text("コーヒー").as_deref(),
            Some(["コ", "ー", "ヒ", "ー"].join(MARK).as_str()),
            "kana runs split the same way",
        );
        assert_eq!(
            search_text("助言23").as_deref(),
            Some(["助", "言", "23"].join(MARK).as_str()),
        );
        assert_eq!(
            search_text("ハﾞス").as_deref(),
            Some(["ハ", "ﾞ", "ス"].join(MARK).as_str()),
        );
        assert_eq!(
            search_text("图书馆中文").as_deref(),
            Some(["图", "书", "馆", "中", "文"].join(MARK).as_str()),
        );
    }

    #[test]
    fn parent_links_chain_onto_the_previous_row() {
        // Mirrors the upstream thread-cache rule: rows stored without a
        // parentId chain onto the row before them, an explicit null stays,
        // and present links are untouched.
        fn row(id: &str, parent: Option<Option<&str>>) -> Value {
            let mut message = Map::from_iter([("id".to_owned(), json!(id))]);
            if let Some(link) = parent {
                message.insert("parentId".to_owned(), json!(link));
            }
            Value::Object(message)
        }
        let mut messages = vec![
            row("a", None),
            row("b", None),
            row("c", Some(Some("a"))),
            row("d", Some(None)),
            row("e", None),
        ];
        normalize_parents(&mut messages, Some("older"));
        let links: Vec<Option<&str>> = messages
            .iter()
            .map(|message| message["parentId"].as_str())
            .collect();
        assert_eq!(
            links,
            [Some("older"), Some("a"), Some("a"), None, Some("d")]
        );
        assert_eq!(messages[0]["parentId"], json!("older"));
        assert!(messages[3].get("parentId").is_some());
    }

    #[test]
    fn first_row_without_a_parent_links_to_nothing() {
        fn row(id: &str) -> Value {
            Value::Object(Map::from_iter([("id".to_owned(), json!(id))]))
        }
        let mut messages = vec![row("a"), row("b")];
        normalize_parents(&mut messages, None);
        assert_eq!(messages[0]["parentId"], Value::Null);
        assert_eq!(messages[1]["parentId"], json!("a"));
    }

    #[test]
    fn page_shapes_media_like_the_upstream_page_message() -> io::Result<()> {
        use omb_backend::workspace_lease::WorkspaceLease;

        let output = "a".repeat(999) + "\u{1f401} and more";
        let rows = [
            json!({"id": "line", "at": 1, "role": "user", "kind": "text", "text": "Line"}),
            json!({"id": "step", "at": 2, "role": "bot", "kind": "activity", "parentId": "line",
                "tool": {"name": "Example", "output": output}}),
            json!({"id": "shot", "at": 3, "role": "bot", "kind": "screen", "parentId": "step",
                "png": "c2NyZWVuIGZpeHR1cmU=", "mime": "image/png"}),
            json!({"id": "blank", "at": 4, "role": "bot", "kind": "screen", "parentId": "shot",
                "png": null}),
        ];
        let dir = tempfile::tempdir()?;
        sql(Connection::open(dir.path().join("messages.db"))).and_then(|db| {
            sql(db.execute_batch(
                "CREATE TABLE messages (thread_id TEXT NOT NULL, id TEXT NOT NULL, at INTEGER NOT NULL,
              role TEXT NOT NULL, kind TEXT NOT NULL, text TEXT, json TEXT NOT NULL, search_text TEXT,
              PRIMARY KEY (thread_id, id));
             CREATE TABLE thread_state (thread_id TEXT PRIMARY KEY, active_leaf_id TEXT);",
            ))
        })?;
        let seed = sql(Connection::open(dir.path().join("messages.db")))?;
        for row in &rows {
            sql(seed.execute(
                "INSERT INTO messages (thread_id, id, at, role, kind, text, json, search_text)
                 VALUES ('t', ?1, ?2, ?3, ?4, NULL, ?5, NULL)",
                rusqlite::params![
                    row["id"].as_str().expect("row id"),
                    row["at"].as_i64().expect("row at"),
                    row["role"].as_str().expect("row role"),
                    row["kind"].as_str().expect("row kind"),
                    row.to_string(),
                ],
            ))?;
        }
        sql(seed.execute(
            "INSERT INTO thread_state (thread_id, active_leaf_id) VALUES ('t', 'blank')",
            [],
        ))?;
        drop(seed);

        let lease = WorkspaceLease::acquire(dir.path())?;
        let history = History::open(&lease)?;
        let page = history.page("t", 50, Anchor::Latest)?.expect("media page");
        assert_eq!(page.messages.len(), 4);
        assert_eq!(page.messages[1]["tool"]["output"], json!("a".repeat(999)));
        assert_eq!(page.messages[1]["tool"]["clipped"], json!(true));
        assert!(page.messages[2].get("png").is_none());
        assert_eq!(page.messages[2]["hasImage"], json!(true));
        assert_eq!(page.messages[2]["mime"], json!("image/png"));
        assert_eq!(page.messages[3]["png"], Value::Null);
        assert!(page.messages[3].get("hasImage").is_none());
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn read_slots_queue_a_bounded_number_of_waiters_until_a_deadline() {
        let slots = ReadSlots::new(1, 1);
        let running = slots.acquire().await.expect("free slot");
        let queued = tokio::spawn({
            let slots = slots.clone();
            async move { slots.acquire().await }
        });
        tokio::task::yield_now().await;
        assert!(
            slots.acquire().await.is_none(),
            "a second waiter exceeds the bound"
        );
        drop(running);
        let granted = queued
            .await
            .unwrap()
            .expect("the waiter takes the released slot");
        let late = tokio::spawn({
            let slots = slots.clone();
            async move { slots.acquire().await }
        });
        tokio::time::advance(READ_QUEUE_WAIT + std::time::Duration::from_millis(1)).await;
        assert!(
            late.await.unwrap().is_none(),
            "a waiter gives up after the deadline"
        );
        drop(granted);
        assert!(slots.acquire().await.is_some());
    }

    #[tokio::test]
    async fn asset_transfer_holds_its_slot_and_scrubs_mobile_tool_output() {
        let slots = Arc::new(Semaphore::new(1));
        let permit = slots.clone().try_acquire_owned().expect("available slot");
        let output = "x".repeat(130 * 1024);
        let row = json!({
            "tool": { "output": {
                "text": output,
                "nested": [{ "resumeCursors": "private", "sshAlias": "private", "label": "visible" }]
            }}
        });
        let reply = MessageAsset::Tool.response(row, super::super::FixturePeer::Companion, permit);
        assert_eq!(reply.status(), StatusCode::OK);
        assert_eq!(slots.available_permits(), 0);
        let expected_length = reply.headers()[header::CONTENT_LENGTH]
            .to_str()
            .unwrap()
            .parse::<usize>()
            .unwrap();
        let mut stream = reply.into_body().into_data_stream();
        use futures_util::StreamExt;
        let first = stream.next().await.unwrap().unwrap();
        assert_eq!(first.len(), 64 * 1024);
        assert_eq!(slots.available_permits(), 0);
        let mut bytes = first.to_vec();
        while let Some(chunk) = stream.next().await {
            bytes.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(bytes.len(), expected_length);
        assert_eq!(slots.available_permits(), 1);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "output": { "text": output, "nested": [{ "label": "visible" }] } }),
        );
    }

    #[test]
    fn message_subroutes_serve_the_stored_asset_and_full_output() -> io::Result<()> {
        use omb_backend::workspace_lease::WorkspaceLease;

        let output = "b".repeat(1200);
        let rows = [
            json!({"id": "line", "at": 1, "role": "user", "kind": "text", "text": "Line"}),
            json!({"id": "step", "at": 2, "role": "bot", "kind": "activity", "parentId": "line",
                "tool": {"name": "Example", "output": output}}),
            json!({"id": "shot", "at": 3, "role": "bot", "kind": "screen", "parentId": "step",
                "png": "c2NyZWVuIGZpeHR1cmU=", "mime": "image/png"}),
            json!({"id": "bare", "at": 4, "role": "bot", "kind": "screen", "parentId": "shot",
                "png": "aGk="}),
            json!({"id": "large", "at": 5, "role": "bot", "kind": "screen", "parentId": "bare",
                "png": "A".repeat(MAX_PAGE_BYTES)}),
        ];
        let dir = tempfile::tempdir()?;
        sql(Connection::open(dir.path().join("messages.db"))).and_then(|db| {
            sql(db.execute_batch(
                "CREATE TABLE messages (thread_id TEXT NOT NULL, id TEXT NOT NULL, at INTEGER NOT NULL,
              role TEXT NOT NULL, kind TEXT NOT NULL, text TEXT, json TEXT NOT NULL, search_text TEXT,
              PRIMARY KEY (thread_id, id));
             CREATE TABLE thread_state (thread_id TEXT PRIMARY KEY, active_leaf_id TEXT);",
            ))
        })?;
        let seed = sql(Connection::open(dir.path().join("messages.db")))?;
        for row in &rows {
            sql(seed.execute(
                "INSERT INTO messages (thread_id, id, at, role, kind, text, json, search_text)
                 VALUES ('t', ?1, ?2, ?3, ?4, NULL, ?5, NULL)",
                rusqlite::params![
                    row["id"].as_str().expect("row id"),
                    row["at"].as_i64().expect("row at"),
                    row["role"].as_str().expect("row role"),
                    row["kind"].as_str().expect("row kind"),
                    row.to_string(),
                ],
            ))?;
        }
        drop(seed);

        let lease = WorkspaceLease::acquire(dir.path())?;
        let history = History::open(&lease)?;
        assert!(history.message("t", "missing", None)?.is_none());
        assert!(
            history
                .message("other-thread", "shot", Some(MAX_PAGE_BYTES))?
                .is_none()
        );
        assert_eq!(
            history
                .message("t", "large", Some(MAX_PAGE_BYTES))
                .unwrap_err()
                .kind(),
            io::ErrorKind::FileTooLarge,
        );
        assert!(history.message("t", "large", None)?.is_some());
        let stored = history.message("t", "shot", None)?.expect("stored row");
        assert_eq!(stored["png"], json!("c2NyZWVuIGZpeHR1cmU="));
        let (mime, bytes) = image_asset(&stored).expect("screen asset");
        assert_eq!(mime.as_bytes(), b"image/png");
        assert_eq!(bytes, b"screen fixture");
        let (fallback, _) = image_asset(&history.message("t", "bare", None)?.expect("bare row"))
            .expect("bare asset");
        assert_eq!(fallback.as_bytes(), b"image/png");
        assert!(image_asset(&history.message("t", "step", None)?.expect("activity row")).is_none());
        assert!(image_asset(&history.message("t", "line", None)?.expect("text row")).is_none());
        let output = full_tool_output(history.message("t", "step", None)?.expect("output row"))
            .expect("stored output");
        assert_eq!(output.as_str().expect("output text").len(), 1200);
        assert!(
            full_tool_output(history.message("t", "line", None)?.expect("plain row")).is_none()
        );
        Ok(())
    }

    #[test]
    fn rejected_turn_leaves_no_rows_behind() -> io::Result<()> {
        use omb_backend::workspace_lease::WorkspaceLease;

        let dir = tempfile::tempdir()?;
        sql(Connection::open(dir.path().join("messages.db"))).and_then(|db| {
            sql(db.execute_batch(
                "CREATE TABLE messages (thread_id TEXT NOT NULL, id TEXT NOT NULL, at INTEGER NOT NULL,
              role TEXT NOT NULL, kind TEXT NOT NULL, text TEXT, json TEXT NOT NULL, search_text TEXT,
              PRIMARY KEY (thread_id, id));
             CREATE TABLE thread_state (thread_id TEXT PRIMARY KEY, active_leaf_id TEXT);
             CREATE TRIGGER reject_bot BEFORE INSERT ON messages
              WHEN NEW.role = 'bot'
              BEGIN SELECT RAISE(ABORT, 'fixture rejected reply'); END;",
            ))
        })?;
        let lease = WorkspaceLease::acquire(dir.path())?;
        let seed = sql(Connection::open(dir.path().join("messages.db")))?;
        sql(seed.execute(
            "INSERT INTO messages (thread_id, id, at, role, kind, text, json, search_text)
             VALUES ('t', 'line', 1, 'user', 'text', 'Line',
                     '{\"id\":\"line\",\"at\":1,\"role\":\"user\",\"kind\":\"text\",\"text\":\"Line\"}', 'Line')",
            [],
        ))?;
        sql(seed.execute(
            "INSERT INTO thread_state (thread_id, active_leaf_id) VALUES ('t', 'line')",
            [],
        ))?;
        drop(seed);

        let history = History::open(&lease)?;
        let before = history.page("t", 50, Anchor::Latest)?.expect("seeded page");
        assert!(History::append_turn(&lease, "t", &"hi".into(), None, &["reply".into()]).is_err());
        let after = history
            .page("t", 50, Anchor::Latest)?
            .expect("page after abort");
        assert_eq!(
            serde_json::to_value(&before).expect("serializable page"),
            serde_json::to_value(&after).expect("serializable page")
        );
        Ok(())
    }

    #[test]
    fn rejected_digest_keeps_the_committed_reply_unsettled() -> io::Result<()> {
        use super::{Completion, LiveOutcome};
        use omb_backend::workspace_lease::WorkspaceLease;

        let dir = tempfile::tempdir()?;
        let db = sql(Connection::open(dir.path().join("messages.db")))?;
        sql(db.execute_batch(
            "CREATE TABLE messages (thread_id TEXT NOT NULL, id TEXT NOT NULL, at INTEGER NOT NULL,
                role TEXT NOT NULL, kind TEXT NOT NULL, text TEXT, json TEXT NOT NULL, search_text TEXT,
                PRIMARY KEY (thread_id, id));
             CREATE TABLE thread_state (thread_id TEXT PRIMARY KEY, active_leaf_id TEXT);
             CREATE TRIGGER reject_digest BEFORE INSERT ON messages
             WHEN NEW.kind = 'digest'
             BEGIN SELECT RAISE(ABORT, 'fixture rejected digest'); END;",
        ))?;
        let lease = WorkspaceLease::acquire(dir.path())?;
        let history = History::open(&lease)?;
        let (user, _) = History::start_turn(&lease, "thread", &"Ask".into(), None)?;
        let user_id = user["id"].as_str().expect("request ID");
        let reply = History::append_live_answer(&lease, "thread", "turn", user_id, "找猫。")?;
        let outcome = LiveOutcome::Answered(Completion {
            context_tokens: None,
            usage: None,
            cost: None,
            context_window: None,
            previewed: false,
        });

        let result =
            History::settle_turn(&lease, "thread", "bot", "turn", user.clone(), &outcome, &[]);
        assert!(
            matches!(result, Err(error) if error.to_string().contains("fixture rejected digest"))
        );
        let unchanged = history.page("thread", 50, Anchor::Latest)?.expect("thread");
        assert_eq!(unchanged.active_leaf_id.as_deref(), reply["id"].as_str());
        assert_eq!(unchanged.messages, [user.clone(), reply]);

        sql(db.execute_batch("DROP TRIGGER reject_digest"))?;
        let saved = History::settle_turn(&lease, "thread", "bot", "turn", user, &outcome, &[])?;
        let indexed: String = sql(db.query_row(
            "SELECT search_text FROM messages WHERE thread_id = 'thread' AND kind = 'digest'",
            [],
            |row| row.get(0),
        ))?;
        assert!(indexed.contains("找\u{200b}猫"));
        let restored = history.page("thread", 50, Anchor::Latest)?.expect("thread");
        assert_eq!(
            restored.active_leaf_id.as_deref(),
            saved.digest["id"].as_str()
        );
        assert_eq!(restored.messages.last(), Some(&saved.digest));
        assert_eq!(restored.messages.len(), 3);
        Ok(())
    }

    #[test]
    fn pages_chain_and_append_round_trip_through_sqlite() -> io::Result<()> {
        use omb_backend::workspace_lease::WorkspaceLease;

        fn message(id: &str, at: u64, parent: Option<&str>, send_id: Option<&str>) -> Value {
            let mut row = Map::from_iter([
                ("id".to_owned(), json!(id)),
                ("at".to_owned(), json!(at)),
                ("role".to_owned(), json!("user")),
                ("kind".to_owned(), json!("text")),
                ("text".to_owned(), json!(format!("line {id}"))),
            ]);
            if let Some(link) = parent {
                row.insert("parentId".to_owned(), json!(link));
            }
            if let Some(send) = send_id {
                row.insert("sendId".to_owned(), json!(send));
            }
            Value::Object(row)
        }

        let dir = tempfile::tempdir()?;
        sql(Connection::open(dir.path().join("messages.db"))).and_then(|db| {
            sql(db.execute_batch(
                "CREATE TABLE messages (thread_id TEXT NOT NULL, id TEXT NOT NULL, at INTEGER NOT NULL,
              role TEXT NOT NULL, kind TEXT NOT NULL, text TEXT, json TEXT NOT NULL, search_text TEXT,
              PRIMARY KEY (thread_id, id));
             CREATE TABLE thread_state (thread_id TEXT PRIMARY KEY, active_leaf_id TEXT);
             CREATE TABLE chat_followups (id TEXT, kind TEXT, owner_id TEXT, thread_id TEXT, send_id TEXT, status TEXT, payload TEXT);
             INSERT INTO chat_followups VALUES ('q', 'bot', 'bot', 't', 'queued-send-id', 'pending', '{\"text\":\"waiting\"}');",
            ))
        })?;
        let seed = sql(Connection::open(dir.path().join("messages.db")))?;
        for (id, at, parent, send) in [
            ("m1", 1, None, None),
            ("m2", 2, Some("m1"), None),
            ("m3", 3, Some("m2"), Some("seed-send-id-0001")),
        ] {
            let row = message(id, at, parent, send);
            sql(seed.execute(
                "INSERT INTO messages (thread_id, id, at, role, kind, text, json, search_text)
                 VALUES ('t', ?1, ?2, 'user', 'text', ?3, ?4, NULL)",
                rusqlite::params![id, at as i64, format!("line {id}"), row.to_string()],
            ))?;
        }
        sql(seed.execute(
            "INSERT INTO thread_state (thread_id, active_leaf_id) VALUES ('t', 'm3')",
            [],
        ))?;
        drop(seed);

        let lease = WorkspaceLease::acquire(dir.path())?;
        let history = History::open(&lease)?;
        let page = history.page("t", 50, Anchor::Latest)?.expect("seed page");
        let ids: Vec<&str> = page
            .messages
            .iter()
            .map(|message| message["id"].as_str().expect("row id"))
            .collect();
        assert_eq!(ids, ["m1", "m2", "m3"]);
        assert!(!page.has_more);
        assert_eq!(page.active_leaf_id.as_deref(), Some("m3"));
        assert_eq!(page.messages[0]["parentId"], Value::Null);
        assert_eq!(page.messages[2]["parentId"], json!("m2"));
        let super::SendReceipt::Accepted(receipt) =
            history.receipt("bot", "t", "seed-send-id-0001")?
        else {
            panic!("expected the seed receipt");
        };
        assert_eq!(receipt["id"], json!("m3"));

        let file = lease.directory().join("messages.db");
        let setup = sql(Connection::open(&file))?;
        sql(setup.pragma_update(None, "journal_mode", "WAL"))?;
        drop(setup);
        let writer = MessageWriter {
            db: Mutex::new(Some(MessageWriter::connect(&file)?)),
            file,
        };
        let text = "line m3".into();
        let retry = writer.start_bot_turn(&lease, "bot", "t", &text, Some("seed-send-id-0001"))?;
        assert!(matches!(
            retry,
            super::TurnStart::Existing(super::StoredReceipt::Accepted(row)) if row["id"] == "m3"
        ));
        assert_eq!(
            history
                .page("t", 50, Anchor::Latest)?
                .expect("seed page")
                .messages
                .len(),
            3
        );

        let text = "new request".into();
        let second_writer = MessageWriter {
            db: Mutex::new(Some(MessageWriter::connect(&writer.file)?)),
            file: writer.file.clone(),
        };
        let ready = std::sync::Barrier::new(2);
        let send = |writer: &MessageWriter| {
            ready.wait();
            writer.start_bot_turn(
                &lease,
                "bot",
                "concurrent",
                &text,
                Some("concurrent-send-id"),
            )
        };
        let (left, right) = std::thread::scope(|scope| {
            let left = scope.spawn(|| send(&writer));
            let right = scope.spawn(|| send(&second_writer));
            (left.join().unwrap(), right.join().unwrap())
        });
        let (started, replay) = match (left?, right?) {
            (TurnStart::Started(row, at), TurnStart::Existing(StoredReceipt::Accepted(replay)))
            | (TurnStart::Existing(StoredReceipt::Accepted(replay)), TurnStart::Started(row, at)) =>
            {
                assert!(!at.is_empty());
                (row, replay)
            }
            _ => panic!("expected one new request and one accepted retry"),
        };
        assert_eq!(started, replay);
        let mut conflicting: TurnText = "different request".into();
        let retry = |text: &TurnText| {
            writer.start_bot_turn(
                &lease,
                "bot",
                "concurrent",
                text,
                Some("concurrent-send-id"),
            )
        };
        assert!(matches!(
            retry(&conflicting)?,
            TurnStart::ConflictingPayload
        ));
        conflicting.text = text.text.clone();
        conflicting.context =
            DataContext::parse(Some(&json!({"cardId": "c_1"}))).expect("valid Data context");
        assert!(matches!(
            retry(&conflicting)?,
            TurnStart::ConflictingPayload
        ));
        assert_eq!(
            history
                .page("concurrent", 50, Anchor::Latest)?
                .expect("new page")
                .messages
                .len(),
            1
        );

        let target = super::super::turn_target::TurnTarget {
            bot_id: "bot".into(),
            thread: "concurrent".into(),
        };
        let outcome = super::LiveOutcome::Answered(super::Completion {
            context_tokens: None,
            usage: None,
            cost: None,
            context_window: None,
            previewed: false,
        });
        let committed = writer.commit_bot_reply(
            &lease,
            &target,
            "turn",
            started["id"].as_str().unwrap(),
            "reply",
            "text-test-reply",
        )?;
        let finish = || {
            writer.finish_bot_turn(
                &lease,
                &target,
                "turn",
                started["id"].as_str().expect("request ID"),
                &outcome,
            )
        };
        let fault = sql(Connection::open(&writer.file))?;
        sql(fault.execute_batch(
            "CREATE TRIGGER reject_finish_digest BEFORE INSERT ON messages
             WHEN NEW.kind = 'digest'
             BEGIN SELECT RAISE(ABORT, 'fixture rejected digest'); END;",
        ))?;
        assert!(
            matches!(finish(), Err(error) if error.to_string().contains("fixture rejected digest"))
        );
        let pending = history
            .page("concurrent", 50, Anchor::Latest)?
            .expect("pending page");
        assert_eq!(pending.messages, [started.clone(), committed.clone()]);
        assert_eq!(pending.active_leaf_id.as_deref(), committed["id"].as_str());
        sql(fault.execute_batch("DROP TRIGGER reject_finish_digest"))?;

        let settlement = finish()?;
        assert_eq!(settlement.user["requestPending"], false);
        let terminal = settlement.terminal.expect("terminal reply");
        assert_eq!(terminal["id"], committed["id"]);
        assert_eq!(terminal["text"], "reply");
        assert_eq!(terminal["turnTerminal"], true);
        assert!(finish().is_err());
        let settled = history
            .page("concurrent", 50, Anchor::Latest)?
            .expect("settled page");
        assert_eq!(settled.messages.len(), 3);
        assert_eq!(
            settled.active_leaf_id.as_deref(),
            settlement.digest["id"].as_str()
        );
        let next = match writer.start_bot_turn(&lease, "bot", "concurrent", &"next".into(), None)? {
            TurnStart::Started(next, _) => next,
            _ => panic!("expected a new request"),
        };
        let replay = history.claude_prompt_history(
            "concurrent",
            next["id"].as_str().expect("next request ID"),
            "MausBot",
            false,
            24_000,
        )?;
        assert_eq!(
            replay
                .transcript
                .iter()
                .filter(|line| line.role == Role::User)
                .count(),
            1
        );
        assert!(replay.transcript.iter().all(|line| line.text != "next"));
        assert!(
            history
                .claude_prompt_history(
                    "concurrent",
                    started["id"].as_str().expect("first request ID"),
                    "MausBot",
                    false,
                    24_000,
                )
                .is_err()
        );
        let mut cancelled = started.clone();
        cancelled["requestCancelled"] = json!(true);
        let request_id = cancelled["id"].as_str().expect("request ID");
        writer.write(&lease, |tx| {
            super::update_message(tx, &target.thread, &cancelled)?;
            super::set_leaf(tx, &target.thread, request_id)
        })?;
        assert!(
            matches!(finish(), Err(error) if error.to_string() == "live request is no longer pending")
        );

        let failed_target = super::super::turn_target::TurnTarget {
            bot_id: "bot".into(),
            thread: "failed-start".into(),
        };
        let TurnStart::Started(request, _) =
            writer.start_bot_turn(&lease, "bot", &failed_target.thread, &text, None)?
        else {
            panic!("expected new request");
        };
        let request_id = request["id"].as_str().expect("request ID");
        let fail = || {
            writer.fail_bot_turn_start(
                &lease,
                &failed_target,
                request_id,
                "Could not start.",
                false,
            )
        };
        let activity = fail()?;
        assert!(fail().is_err());
        assert_eq!(activity["turnSucceeded"], false);
        assert_eq!(
            activity["tool"],
            json!({"name": "error: Could not start.", "ok": false})
        );
        let failed = history
            .page(&failed_target.thread, 50, Anchor::Latest)?
            .unwrap();
        assert_eq!(failed.messages, [request, activity.clone()]);
        assert_eq!(failed.active_leaf_id.as_deref(), activity["id"].as_str());
        assert_eq!(failed.messages[0]["requestPending"], true);

        let TurnStart::Started(request, _) =
            writer.start_bot_turn(&lease, "bot", &failed_target.thread, &text, None)?
        else {
            panic!("expected new request");
        };
        let request_id = request["id"].as_str().expect("request ID");
        let committed = writer.commit_bot_reply(
            &lease,
            &failed_target,
            "failed-turn",
            request_id,
            "partial reply",
            "text-test-partial",
        )?;
        let fail = || {
            writer.fail_running_bot_turn(
                &lease,
                &failed_target,
                "failed-turn",
                request_id,
                ("Engine exited.", &Value::Null),
                None,
            )
        };
        sql(fault.execute_batch(
            "CREATE TRIGGER reject_failure_activity BEFORE INSERT ON messages
             WHEN NEW.kind = 'activity'
             BEGIN SELECT RAISE(ABORT, 'fixture rejected activity'); END;",
        ))?;
        assert!(
            matches!(fail(), Err(error) if error.to_string().contains("fixture rejected activity"))
        );
        assert_eq!(
            history
                .page(&failed_target.thread, 50, Anchor::Latest)?
                .unwrap()
                .active_leaf_id
                .as_deref(),
            committed["id"].as_str()
        );
        sql(fault.execute_batch("DROP TRIGGER reject_failure_activity"))?;
        let (terminal, activity, notice, digest) = fail()?;
        assert!(notice.is_none());
        let activity = activity.expect("failure row");
        let terminal = terminal.expect("partial reply");
        assert_eq!(terminal["id"], committed["id"]);
        assert_eq!(terminal["text"], "partial reply");
        assert_eq!(terminal["turnSucceeded"], false);
        assert_eq!(terminal["turnTerminal"], true);
        assert_eq!(activity["parentId"], terminal["id"]);
        assert_eq!(digest["parentId"], activity["id"]);
        assert_eq!(digest["digest"]["error"], "Engine exited.");
        assert_eq!(digest["digest"]["reply"], "partial reply");
        assert_eq!(digest["turnSucceeded"], false);
        assert!(fail().is_err());
        let failed = history
            .page(&failed_target.thread, 50, Anchor::Latest)?
            .unwrap();
        assert_eq!(failed.messages.len(), 6);
        assert_eq!(failed.messages[2], request);
        assert_eq!(failed.messages[2]["requestPending"], true);
        assert_eq!(failed.messages[3..], [terminal, activity, digest]);

        let (user, replies) = History::append_turn(
            &lease,
            "t",
            &"hello".into(),
            Some("turn-send-id-0002"),
            &["hi".into()],
        )?;
        let answer = &replies[0];
        assert_eq!(user["parentId"], json!("m3"));
        assert_eq!(answer["parentId"], user["id"]);
        let next = history.page("t", 50, Anchor::Latest)?.expect("grown page");
        assert_eq!(next.messages.len(), 5);
        assert_eq!(next.active_leaf_id.as_deref(), answer["id"].as_str());
        assert!(matches!(
            history.receipt("bot", "t", "turn-send-id-0002")?,
            super::SendReceipt::Accepted(receipt) if receipt == user
        ));
        assert!(matches!(
            history.receipt("bot", "t", "queued-send-id")?,
            super::SendReceipt::Queued(queued) if queued.id == "q" && queued.text.text == "waiting"
        ));
        assert!(matches!(
            history.receipt("other-bot", "t", "queued-send-id")?,
            super::SendReceipt::New
        ));

        let before = history
            .page("t", 1, Anchor::Before("m3"))?
            .expect("before page");
        let ids: Vec<&str> = before
            .messages
            .iter()
            .map(|message| message["id"].as_str().expect("row id"))
            .collect();
        assert_eq!(ids, ["m2"]);
        assert!(before.has_more);
        let around = history
            .page("t", 2, Anchor::Around("m3"))?
            .expect("around page");
        let ids: Vec<&str> = around
            .messages
            .iter()
            .map(|message| message["id"].as_str().expect("row id"))
            .collect();
        assert_eq!(ids, ["m3", user["id"].as_str().expect("user id")]);
        assert!(around.has_more);
        assert!(history.page("t", 50, Anchor::Before("missing"))?.is_none());
        assert!(history.page("t", 50, Anchor::Around("missing"))?.is_none());
        let empty = history.page("t", 0, Anchor::Latest)?.expect("zero page");
        assert!(empty.messages.is_empty());
        assert!(empty.has_more);
        let empty_around = history
            .page("t", 0, Anchor::Around("m3"))?
            .expect("zero window");
        assert!(empty_around.messages.is_empty());
        assert!(empty_around.has_more);
        Ok(())
    }

    #[test]
    fn appended_turn_pins_the_wire_row_shape() -> io::Result<()> {
        // Mirrors the chat-send contract the socket differential checks: a
        // plain typed line stores no via or sender, the reply chains onto it
        // with the turn pins the desktop client reads.
        use omb_backend::workspace_lease::WorkspaceLease;

        let dir = tempfile::tempdir()?;
        sql(Connection::open(dir.path().join("messages.db"))).and_then(|db| {
            sql(db.execute_batch(
                "CREATE TABLE messages (thread_id TEXT NOT NULL, id TEXT NOT NULL, at INTEGER NOT NULL,
              role TEXT NOT NULL, kind TEXT NOT NULL, text TEXT, json TEXT NOT NULL, search_text TEXT,
              PRIMARY KEY (thread_id, id));
             CREATE TABLE thread_state (thread_id TEXT PRIMARY KEY, active_leaf_id TEXT);",
            ))
        })?;
        let seed = sql(Connection::open(dir.path().join("messages.db")))?;
        sql(seed.execute(
            "INSERT INTO messages (thread_id, id, at, role, kind, text, json, search_text)
             VALUES ('t', 'line', 1, 'user', 'text', 'Line',
                     '{\"id\":\"line\",\"at\":1,\"role\":\"user\",\"kind\":\"text\",\"text\":\"Line\"}', 'Line')",
            [],
        ))?;
        sql(seed.execute(
            "INSERT INTO thread_state (thread_id, active_leaf_id) VALUES ('t', 'line')",
            [],
        ))?;
        drop(seed);

        let lease = WorkspaceLease::acquire(dir.path())?;
        let (user, replies) = History::append_turn(
            &lease,
            "t",
            &"  hello  ".into(),
            Some("send-1"),
            &["hi there".into()],
        )?;
        let answer = &replies[0];
        assert_eq!(user["role"], json!("user"));
        assert_eq!(user["kind"], json!("text"));
        assert_eq!(user["text"], json!("  hello  "));
        assert_eq!(user["sendId"], json!("send-1"));
        assert_eq!(user["parentId"], json!("line"));
        for key in ["via", "sender", "from"] {
            assert!(user.get(key).is_none(), "plain typed line stores no {key}");
        }
        assert_eq!(answer["role"], json!("bot"));
        assert_eq!(answer["kind"], json!("text"));
        assert_eq!(answer["text"], json!("hi there"));
        assert_eq!(answer["parentId"], user["id"]);
        assert_eq!(answer["requestMessageId"], user["id"]);
        assert_eq!(answer["turnTerminal"], json!(true));
        assert_eq!(answer["turnSucceeded"], json!(true));
        assert_eq!(answer["turnCompletedAt"], answer["at"]);
        for key in ["turnId", "itemId"] {
            assert!(
                answer[key].as_str().is_some_and(|id| !id.is_empty()),
                "reply carries {key}"
            );
        }
        for key in ["via", "sender", "from"] {
            assert!(answer.get(key).is_none(), "fixture reply stores no {key}");
        }

        let history = History::open(&lease)?;
        assert_eq!(
            history.message("t", user["id"].as_str().expect("user id"), None)?,
            Some(user.clone())
        );
        assert_eq!(
            history.message("t", answer["id"].as_str().expect("reply id"), None)?,
            Some(answer.clone())
        );
        let page = history.page("t", 50, Anchor::Latest)?.expect("turn page");
        assert_eq!(page.active_leaf_id.as_deref(), answer["id"].as_str());
        assert_eq!(page.messages.len(), 3);

        let (plain, _) = History::append_turn(&lease, "t", &"again".into(), None, &["ok".into()])?;
        assert!(plain.get("sendId").is_none());
        assert_eq!(plain["parentId"], answer["id"]);
        Ok(())
    }
}

#[cfg(test)]
mod properties;

#[cfg(test)]
mod prompt_branch_tests {
    use super::*;

    #[test]
    fn claude_replays_the_selected_ancestry_without_loading_large_sibling_branches()
    -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let db = sql(Connection::open(dir.path().join("messages.db")))?;
        sql(db.execute_batch(
            "CREATE TABLE messages (thread_id TEXT NOT NULL, id TEXT NOT NULL, at INTEGER NOT NULL,
                role TEXT NOT NULL, kind TEXT NOT NULL, text TEXT, json TEXT NOT NULL, search_text TEXT,
                PRIMARY KEY (thread_id, id));
             CREATE TABLE thread_state (thread_id TEXT PRIMARY KEY, active_leaf_id TEXT);
             INSERT INTO messages VALUES ('t', 'root', 0, 'user', 'text', NULL,
               '{\"id\":\"root\",\"role\":\"user\",\"kind\":\"text\",\"text\":\"Root\",\"parentId\":null}', NULL);
             INSERT INTO messages VALUES ('t', 'prior', 1, 'bot', 'text', NULL,
               '{\"id\":\"prior\",\"role\":\"bot\",\"kind\":\"text\",\"text\":\"Prior\"}', NULL);
             WITH RECURSIVE lines(n) AS (VALUES(0) UNION ALL SELECT n+1 FROM lines WHERE n<15000)
             INSERT INTO messages SELECT 't', 'sibling-'||n, n+2, 'bot', 'text', NULL,
               json_object('id', 'sibling-'||n, 'role', 'bot', 'kind', 'text',
                 'parentId', 'root', 'text', 'Unselected sibling transcript payload'), NULL FROM lines;
             INSERT INTO messages VALUES ('t', 'request', 20000, 'user', 'text', NULL,
               '{\"id\":\"request\",\"role\":\"user\",\"kind\":\"text\",\"text\":\"Continue\",\"parentId\":\"prior\",\"requestPending\":true}', NULL);
             INSERT INTO thread_state VALUES ('t', 'request');",
        ))?;
        drop(db);
        let lease = WorkspaceLease::acquire(dir.path())?;
        let history = History::open(&lease)?;
        let replay = history.claude_prompt_history("t", "request", "MausBot", true, 24_000)?;
        let text: Vec<_> = replay
            .transcript
            .iter()
            .map(|line| line.text.as_str())
            .collect();
        assert_eq!(text, ["Root", "Prior"]);
        assert!(replay.rewound);
        let db = sql(Connection::open(dir.path().join("messages.db")))?;
        sql(db.execute_batch(
            "UPDATE messages SET json = json_set(json, '$.parentId',
                CASE WHEN id = 'sibling-0' THEN 'prior' ELSE 'sibling-' || (CAST(substr(id, 9) AS INTEGER) - 1) END)
             WHERE id LIKE 'sibling-%';
             UPDATE messages SET json = json_set(json, '$.parentId', 'sibling-15000') WHERE id = 'request';",
        ))?;
        assert!(
            history
                .claude_prompt_history("t", "request", "MausBot", true, 24_000)
                .unwrap_err()
                .to_string()
                .contains("transcript page exceeds fixture budget")
        );
        Ok(())
    }
}
