use super::queued::{QueueRow, place, queue_chip};
use super::{
    History, SendReceipt, TurnText, active_leaf, insert_live_summary, insert_request, now_ms,
    read_receipt, set_leaf, sql, timestamp, update_message, write_messages,
};
use crate::{
    desktop::FixturePeer,
    workspace::{COMPANION_QUEUE_PREFIX, turn_text::Reply},
};
use omb_backend::workspace_lease::WorkspaceLease;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::io;

const DRAIN_COALESCE_WINDOW_MS: u64 = 120_000;

pub(in crate::workspace) struct QueuedSend {
    pub id: String,
    pub text: TurnText,
    pub at: u64,
    first: bool,
    send_id: Option<String>,
    has_supported_prompt: bool,
}

pub(in crate::workspace) enum QueueCancellation {
    Removed,
    Missing,
    Private,
}

pub(in crate::workspace) struct StartedTurn {
    pub rows: Vec<Value>,
    pub prompt: String,
    pub created_at: String,
}

pub(in crate::workspace) enum SteerClaim {
    Missing,
    Unsupported,
    Claimed(SteeringBatch),
}

pub(in crate::workspace) enum SteeringBatch {
    Queued(Vec<QueuedSend>),
    Direct(QueuedSend),
}

impl SteeringBatch {
    fn items(&self) -> &[QueuedSend] {
        match self {
            Self::Queued(items) => items,
            Self::Direct(item) => std::slice::from_ref(item),
        }
    }

    pub fn chips(&self) -> impl Iterator<Item = Value> + '_ {
        self.items().iter().map(QueuedSend::chip)
    }

    pub fn prompt(&self) -> String {
        self.items()
            .iter()
            .map(|item| item.text.prompt())
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

impl QueuedSend {
    pub fn chip(&self) -> Value {
        queue_chip(&self.id, &self.text.text)
    }

    pub fn visible_to(&self, peer: FixturePeer) -> bool {
        queue_visible_to(&self.id, peer)
    }

    pub(super) fn from_payload(id: String, raw: &str) -> io::Result<Option<Self>> {
        let payload: Value = serde_json::from_str(raw)?;
        let Some(QueueRow {
            text,
            context,
            at,
            first,
        }) = QueueRow::read(&payload)?
        else {
            return Ok(None);
        };
        let mut text = TurnText {
            text: text.to_owned(),
            context,
            line: None,
            reply: None,
        };
        let prompt = payload["prompt"].as_str();
        let quoted = payload["replyToId"].as_str().map(|id| {
            let reply = prompt.and_then(|prompt| Reply::stored(id, prompt, &text.body()));
            (
                reply.is_some(),
                reply.unwrap_or(Reply {
                    id: id.to_owned(),
                    lead: String::new(),
                }),
            )
        });
        let has_supported_prompt = match (&quoted, payload.get("prompt")) {
            (Some((supported, _)), _) => *supported,
            (None, Some(_)) => prompt == Some(text.prompt().as_ref()),
            (None, None) => text.context.is_none(),
        };
        text.reply = quoted.map(|(_, reply)| reply);
        Ok(Some(Self {
            id,
            text,
            at,
            first,
            send_id: payload["sendId"].as_str().map(str::to_owned),
            has_supported_prompt,
        }))
    }
}

fn queue_visible_to(id: &str, peer: FixturePeer) -> bool {
    matches!(peer, FixturePeer::Local) || crate::workspace::companion_queue_id(id)
}

fn supported_pending(
    db: &Connection,
    bot: &str,
    thread: &str,
    allow_prefix: bool,
) -> io::Result<Option<Vec<QueuedSend>>> {
    let mut stmt = sql(db.prepare(
        "SELECT id, payload FROM chat_followups
         WHERE kind = 'bot' AND owner_id = ?1 AND thread_id = ?2 AND status = 'pending' ORDER BY rowid",
    ))?;
    let mut rows = sql(stmt.query((bot, thread)))?;
    let mut queue = Vec::new();
    let mut context_budget = super::MAX_PAGE_BYTES;
    while let Some(row) = sql(rows.next())? {
        let raw: String = sql(row.get(1))?;
        let Some(item) = QueuedSend::from_payload(sql(row.get(0))?, &raw)? else {
            return Ok(None);
        };
        if !item.has_supported_prompt {
            return Ok(None);
        }
        if let Some(context) = &item.text.context {
            let Some(remaining) = context_budget.checked_sub(context.bytes()) else {
                return Ok(allow_prefix.then_some(queue));
            };
            context_budget = remaining;
        }
        place(&mut queue, item.first, item, |item| item.at);
    }
    Ok(Some(queue))
}

pub(super) fn recovered_queue_rows(
    tx: &Connection,
    thread: &str,
    queue: &str,
) -> io::Result<(bool, bool)> {
    sql(tx.query_row(
        "SELECT coalesce(max(role = 'user'), 0), coalesce(max(kind = 'activity'), 0)
                     FROM messages WHERE thread_id = ?1 AND json_extract(json, '$.queueId') = ?2",
        (thread, queue),
        |row| Ok((row.get(0)?, row.get(1)?)),
    ))
}

pub(super) fn append_interrupted_notice(
    tx: &Connection,
    thread: &str,
    queue: &str,
    at: u64,
) -> io::Result<()> {
    let id = uuid::Uuid::new_v4().to_string();
    let notice = json!({
        "id": id, "at": at, "parentId": active_leaf(tx, thread)?,
        "role": "bot", "kind": "activity", "queueId": queue,
        "tool": {
            "ok": false,
            "nameCode": "chat.notice.followupInterrupted",
            "name": "Queued follow-up interrupted by restart or restore — it may have already run. Review the result before sending it again.",
        },
    });
    insert_live_summary(tx, thread, &notice)?;
    set_leaf(tx, thread, &id)?;
    Ok(())
}

fn claim_pending(tx: &Connection, id: &str) -> io::Result<()> {
    sql(tx.execute(
        "UPDATE chat_followups SET status = 'dispatching' WHERE id = ?1",
        [id],
    ))?;
    Ok(())
}

enum FollowUpState {
    Pending,
    Dispatching,
}

fn reserve_followup(
    tx: &Connection,
    bot: &str,
    thread: &str,
    send_id: Option<&str>,
    text: &TurnText,
    state: FollowUpState,
    peer: FixturePeer,
) -> io::Result<Result<QueuedSend, SendReceipt>> {
    if let Some(send_id) = send_id {
        let receipt = read_receipt(tx, super::ReceiptOwner::Bot(bot), thread, send_id)?;
        if !matches!(receipt, SendReceipt::New) {
            return Ok(Err(receipt));
        }
    }
    let uuid = uuid::Uuid::new_v4();
    let id = if matches!(peer, FixturePeer::Companion) {
        format!("{COMPANION_QUEUE_PREFIX}{uuid}")
    } else {
        uuid.to_string()
    };
    let at = now_ms()?;
    let mut payload = json!({
        "messageId": id, "text": text.text, "prompt": text.prompt(), "queuedAt": at,
        "first": true, "trigger": { "kind": "owner" },
    });
    if let Some(send_id) = send_id {
        payload["sendId"] = json!(send_id);
    }
    text.apply_to(&mut payload);
    let status = match state {
        FollowUpState::Pending => "pending",
        FollowUpState::Dispatching => "dispatching",
    };
    sql(tx.execute(
        "INSERT INTO chat_followups (id, kind, owner_id, thread_id, send_id, status, payload)
         VALUES (?1, 'bot', ?2, ?3, ?4, ?5, ?6)",
        (&id, bot, thread, send_id, status, payload.to_string()),
    ))?;
    Ok(Ok(QueuedSend {
        id,
        text: text.clone(),
        at,
        first: true,
        send_id: send_id.map(str::to_owned),
        has_supported_prompt: true,
    }))
}

pub(in crate::workspace) enum QueueRecovery {
    MissingThread,
    LocalTurn,
    KeepForNode,
}

impl History {
    pub(in crate::workspace) fn recover_interrupted_work(
        &self,
        lease: &WorkspaceLease,
        scope: impl Fn(&str, &str) -> QueueRecovery,
    ) -> io::Result<bool> {
        if self
            .database
            .lock()
            .expect("message database lock")
            .is_none()
        {
            return Ok(false);
        }
        write_messages(lease, |tx| {
            #[cfg(feature = "contract-fixture")]
            let mut changed = super::recover_fixture_approvals(tx)?;
            #[cfg(not(feature = "contract-fixture"))]
            let mut changed = false;
            let mut stmt = sql(tx.prepare(
                "SELECT id, owner_id, thread_id, payload FROM chat_followups
                 WHERE kind = 'bot' AND status IN ('dispatching', 'interrupted') ORDER BY rowid",
            ))?;
            let claims = sql(stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            }))?;
            let claims = sql(claims.collect::<rusqlite::Result<Vec<_>>>())?;
            for (id, owner, thread, raw) in claims {
                let scope = scope(&owner, &thread);
                if matches!(scope, QueueRecovery::KeepForNode) {
                    continue;
                }
                let Some(item) = QueuedSend::from_payload(id, &raw)? else {
                    continue;
                };
                if matches!(scope, QueueRecovery::MissingThread) {
                    sql(tx.execute(
                        "UPDATE chat_followups SET status = 'cancelled', payload = ?2 WHERE id = ?1",
                        (&item.id, r#"{"text":""}"#),
                    ))?;
                    changed = true;
                    continue;
                }
                let (has_request, has_notice) = recovered_queue_rows(tx, &thread, &item.id)?;
                let at = now_ms()?;
                if !has_request {
                    insert_request(
                        tx,
                        &thread,
                        &item.text,
                        item.send_id.as_deref(),
                        at,
                        false,
                        Some(&item.id),
                    )?;
                }
                if !has_notice {
                    append_interrupted_notice(tx, &thread, &item.id, at)?;
                }
                sql(tx.execute("DELETE FROM chat_followups WHERE id = ?1", [&item.id]))?;
                changed = true;
            }
            Ok(changed)
        })
    }

    pub(in crate::workspace) fn enqueue(
        lease: &WorkspaceLease,
        bot: &str,
        thread: &str,
        send_id: Option<&str>,
        text: &TurnText,
        peer: FixturePeer,
    ) -> io::Result<(SendReceipt, bool)> {
        write_messages(lease, |tx| {
            Ok(
                match reserve_followup(
                    tx,
                    bot,
                    thread,
                    send_id,
                    text,
                    FollowUpState::Pending,
                    peer,
                )? {
                    Ok(item) => (SendReceipt::Queued(item), true),
                    Err(receipt) => (receipt, false),
                },
            )
        })
    }

    pub(in crate::workspace) fn claim_direct_steering(
        lease: &WorkspaceLease,
        bot: &str,
        thread: &str,
        send_id: Option<&str>,
        text: &TurnText,
        peer: FixturePeer,
    ) -> io::Result<Result<SteeringBatch, SendReceipt>> {
        write_messages(lease, |tx| {
            Ok(reserve_followup(
                tx,
                bot,
                thread,
                send_id,
                text,
                FollowUpState::Dispatching,
                peer,
            )?
            .map(SteeringBatch::Direct))
        })
    }

    pub(in crate::workspace) fn start_queued_turn(
        lease: &WorkspaceLease,
        bot: &str,
        thread: &str,
        refusal: Option<&str>,
    ) -> io::Result<Option<StartedTurn>> {
        write_messages(lease, |tx| {
            let Some(queue) = supported_pending(tx, bot, thread, true)? else {
                return Ok(None);
            };
            if queue.is_empty() {
                return Ok(None);
            }
            let end = queue
                .windows(2)
                .position(|pair| {
                    !matches!(
                        pair[1].at.checked_sub(pair[0].at),
                        Some(0..=DRAIN_COALESCE_WINDOW_MS)
                    )
                })
                .map_or(queue.len(), |index| index + 1);
            let at = now_ms()?;
            let mut appended = Vec::with_capacity(end);
            let mut prompt = String::new();
            for (index, item) in queue.into_iter().take(end).enumerate() {
                if index > 0 {
                    prompt.push_str("\n\n");
                }
                prompt.push_str(&item.text.prompt());
                let row = insert_request(
                    tx,
                    thread,
                    &item.text,
                    item.send_id.as_deref(),
                    at,
                    refusal.is_none() && index + 1 == end,
                    Some(&item.id),
                )?;
                if refusal.is_some() {
                    sql(tx.execute("DELETE FROM chat_followups WHERE id = ?1", [&item.id]))?;
                } else {
                    claim_pending(tx, &item.id)?;
                }
                appended.push(row);
            }
            if let Some(reason) = refusal {
                let cause = format!("queued message could not start — {reason}");
                let id = uuid::Uuid::new_v4().to_string();
                let notice = json!({
                    "id": id, "at": at, "parentId": active_leaf(tx, thread)?,
                    "role": "bot", "kind": "activity",
                    "tool": { "ok": false, "name": format!("error: {cause}") },
                });
                insert_live_summary(tx, thread, &notice)?;
                set_leaf(tx, thread, &id)?;
                appended.push(notice);
            }
            Ok(Some(StartedTurn {
                rows: appended,
                prompt,
                created_at: timestamp(tx, at)?,
            }))
        })
    }

    pub(in crate::workspace) fn claim_steering(
        lease: &WorkspaceLease,
        bot: &str,
        thread: &str,
        queue_id: &str,
        peer: FixturePeer,
    ) -> io::Result<SteerClaim> {
        write_messages(lease, |tx| {
            let exists = sql(tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM chat_followups
                 WHERE id = ?1 AND kind = 'bot' AND owner_id = ?2 AND thread_id = ?3 AND status = 'pending')",
                (queue_id, bot, thread),
                |row| row.get::<_, bool>(0),
            ))?;
            if !exists {
                return Ok(SteerClaim::Missing);
            }
            let Some(queue) = supported_pending(tx, bot, thread, false)? else {
                return Ok(SteerClaim::Unsupported);
            };
            if queue.iter().any(|item| !item.visible_to(peer)) {
                return Ok(SteerClaim::Unsupported);
            }
            for item in &queue {
                claim_pending(tx, &item.id)?;
            }
            Ok(SteerClaim::Claimed(SteeringBatch::Queued(queue)))
        })
    }

    pub(in crate::workspace) fn finish_steering(
        lease: &WorkspaceLease,
        thread: &str,
        batch: &SteeringBatch,
        accepted_or_uncertain: bool,
    ) -> io::Result<Vec<Value>> {
        write_messages(lease, |tx| {
            let at = now_ms()?;
            let mut rows = Vec::new();
            for item in batch.items() {
                if accepted_or_uncertain {
                    let queue_id =
                        matches!(batch, SteeringBatch::Queued(_)).then_some(item.id.as_str());
                    let mut row = insert_request(
                        tx,
                        thread,
                        &item.text,
                        item.send_id.as_deref(),
                        at,
                        false,
                        queue_id,
                    )?;
                    row["steered"] = json!(true);
                    update_message(tx, thread, &row)?;
                    sql(tx.execute(
                        "DELETE FROM chat_followups WHERE id = ?1 AND status = 'dispatching'",
                        [&item.id],
                    ))?;
                    rows.push(row);
                } else {
                    sql(tx.execute("UPDATE chat_followups SET status = 'pending' WHERE id = ?1 AND status = 'dispatching'", [&item.id]))?;
                }
            }
            Ok(rows)
        })
    }

    pub(in crate::workspace) fn pending_queues(&self) -> io::Result<Vec<(String, String)>> {
        let guard = self.database.lock().expect("message database lock");
        let Some(db) = guard.as_ref() else {
            return Ok(Vec::new());
        };
        let mut stmt = sql(db.prepare(
            "SELECT DISTINCT owner_id, thread_id FROM chat_followups
             WHERE kind = 'bot' AND status = 'pending' ORDER BY rowid",
        ))?;
        let rows = sql(stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?))))?;
        sql(rows.collect::<rusqlite::Result<Vec<_>>>())
    }

    pub(in crate::workspace) fn release_dispatched(
        lease: &WorkspaceLease,
        ids: &[String],
    ) -> io::Result<()> {
        write_messages(lease, |tx| {
            for id in ids {
                sql(tx.execute(
                    "DELETE FROM chat_followups WHERE id = ?1 AND status = 'dispatching'",
                    [id],
                ))?;
            }
            Ok(())
        })
    }

    pub(in crate::workspace) fn cancel_followup(
        lease: &WorkspaceLease,
        bot: &str,
        thread: &str,
        queue: &str,
        peer: FixturePeer,
    ) -> io::Result<QueueCancellation> {
        if !queue_visible_to(queue, peer) {
            return Ok(QueueCancellation::Private);
        }
        write_messages(lease, |tx| {
            let raw: Option<String> = sql(tx.query_row(
                "SELECT payload FROM chat_followups
                 WHERE id = ?1 AND kind = 'bot' AND owner_id = ?2 AND thread_id = ?3 AND status = 'pending'",
                (queue, bot, thread),
                |row| row.get(0),
            ).optional())?;
            let Some(raw) = raw else {
                return Ok(QueueCancellation::Missing);
            };
            let Some(_) = QueuedSend::from_payload(queue.to_owned(), &raw)? else {
                return Ok(QueueCancellation::Missing);
            };
            sql(tx.execute(
                "UPDATE chat_followups SET status = 'cancelled', payload = ?2 WHERE id = ?1",
                (queue, r#"{"text":""}"#),
            ))?;
            Ok(QueueCancellation::Removed)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn queue_db() -> io::Result<(tempfile::TempDir, Connection)> {
        let root = tempfile::tempdir()?;
        let db = sql(Connection::open(root.path().join("messages.db")))?;
        sql(db.execute_batch(
            "CREATE TABLE messages (
                thread_id TEXT, id TEXT, at INTEGER, role TEXT, kind TEXT, text TEXT,
                json TEXT, search_text TEXT, PRIMARY KEY (thread_id, id));
             CREATE TABLE thread_state (thread_id TEXT PRIMARY KEY, active_leaf_id TEXT);
             CREATE TABLE chat_followups (
                id TEXT PRIMARY KEY, kind TEXT, owner_id TEXT, thread_id TEXT, send_id TEXT,
                status TEXT, payload TEXT);",
        ))?;
        Ok((root, db))
    }

    #[test]
    fn queued_chips_keep_row_validation_and_order_without_rendering_prompts() -> io::Result<()> {
        let (root, db) = queue_db()?;
        let query = "INSERT INTO chat_followups VALUES (?1, 'bot', ?2, 't', NULL, 'pending', ?3)";
        for (id, payload) in [
            ("later", json!({ "text": "later", "queuedAt": 20 })),
            (
                "valid",
                json!({
                    "text": "show only this", "queuedAt": 10, "first": true,
                    "prompt": "a different prompt", "replyToId": "reply",
                    "dataContext": { "cardId": "c_1", "draftSql": "é".repeat(50 * 1024) }
                }),
            ),
            (
                "oversized",
                json!({ "text": "hide", "dataContext": { "cardId": "c_1", "draftSql": "é".repeat(50 * 1024 + 1) } }),
            ),
            (
                "extra",
                json!({ "text": "hide", "dataContext": { "cardId": "c_1", "extra": true } }),
            ),
            ("private", json!({ "sender": "other" })),
            (
                "old",
                json!({ "text": "old", "first": true, "dataContext": null }),
            ),
            (
                "same-time",
                json!({ "text": "same time", "queuedAt": 10, "first": true }),
            ),
        ] {
            sql(db.execute(query, (id, "b", payload.to_string())))?;
        }
        sql(db.execute(query, ("foreign", "other", "invalid json")))?;
        let lease = WorkspaceLease::acquire(root.path())?;
        let history = History::open(&lease)?;
        let chips = || history.queued_chips(|bot, thread| bot == "b" && thread == "t");
        assert_eq!(
            chips()?,
            json!({ "t": [
                { "queueId": "old", "text": "old" },
                { "queueId": "valid", "text": "show only this" },
                { "queueId": "same-time", "text": "same time" },
                { "queueId": "later", "text": "later" },
            ] })
        );
        sql(db.execute(query, ("missing-text", "b", "{}")))?;
        assert_eq!(chips().unwrap_err().to_string(), "queued text is absent");
        Ok(())
    }

    #[test]
    fn a_rejected_queue_batch_leaves_every_receipt_pending() -> io::Result<()> {
        let (root, db) = queue_db()?;
        sql(db.execute_batch(
            "CREATE TRIGGER reject_second BEFORE INSERT ON messages WHEN NEW.text = 'two'
             BEGIN SELECT RAISE(ABORT, 'fixture rejected queued message'); END;",
        ))?;
        let lease = WorkspaceLease::acquire(root.path())?;
        let history = History::open(&lease)?;
        for text in ["one", "two"] {
            let (receipt, created) = History::enqueue(
                &lease,
                "b",
                "t",
                Some(text),
                &text.into(),
                FixturePeer::Local,
            )?;
            assert!(matches!(receipt, SendReceipt::Queued(_)) && created);
        }
        let rejected = History::start_queued_turn(&lease, "b", "t", None);
        assert!(
            matches!(rejected, Err(error) if error.to_string().contains("fixture rejected queued message"))
        );
        let page = history
            .page("t", 20, super::super::Anchor::Latest)?
            .expect("thread page");
        assert!(page.messages.is_empty());
        assert!(page.active_leaf_id.is_none());
        for text in ["one", "two"] {
            assert!(matches!(
                history.receipt("b", "t", text)?,
                SendReceipt::Queued(_)
            ));
        }

        sql(db.execute_batch("DROP TRIGGER reject_second"))?;
        let turn = History::start_queued_turn(&lease, "b", "t", None)?.expect("pending batch");
        assert_eq!(turn.prompt, "one\n\ntwo");
        assert_eq!(turn.rows.len(), 2);
        assert!(History::start_queued_turn(&lease, "b", "t", None)?.is_none());
        for (key, row) in ["one", "two"].into_iter().zip(turn.rows) {
            assert!(
                matches!(history.receipt("b", "t", key)?, SendReceipt::Accepted(saved) if saved == row)
            );
        }
        Ok(())
    }
    #[test]
    fn only_a_definite_steer_refusal_returns_the_batch_to_the_queue() -> io::Result<()> {
        let (root, _db) = queue_db()?;
        let lease = WorkspaceLease::acquire(root.path())?;
        let history = History::open(&lease)?;
        let (receipt, created) = History::enqueue(
            &lease,
            "b",
            "t",
            Some("key"),
            &"first".into(),
            FixturePeer::Local,
        )?;
        let SendReceipt::Queued(queued) = receipt else {
            panic!("missing queue receipt");
        };
        assert!(created);
        let SteerClaim::Claimed(batch) =
            History::claim_steering(&lease, "b", "t", &queued.id, FixturePeer::Local)?
        else {
            panic!("missing steering claim");
        };
        assert!(History::start_queued_turn(&lease, "b", "t", None)?.is_none());
        assert!(History::finish_steering(&lease, "t", &batch, false)?.is_empty());
        assert!(
            matches!(history.receipt("b", "t", "key")?, SendReceipt::Queued(item) if item.id == queued.id)
        );
        let SteerClaim::Claimed(batch) =
            History::claim_steering(&lease, "b", "t", &queued.id, FixturePeer::Local)?
        else {
            panic!("missing restored claim");
        };
        let rows = History::finish_steering(&lease, "t", &batch, true)?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["steered"], true);
        assert_eq!(rows[0]["queueId"], queued.id);
        assert!(History::start_queued_turn(&lease, "b", "t", None)?.is_none());
        assert!(
            matches!(history.receipt("b", "t", "key")?, SendReceipt::Accepted(row) if row == rows[0])
        );
        assert!(matches!(
            History::claim_steering(&lease, "b", "t", &queued.id, FixturePeer::Local)?,
            SteerClaim::Missing
        ));
        Ok(())
    }

    #[test]
    fn a_cancelled_followup_leaves_the_queue_once() -> io::Result<()> {
        let (root, _db) = queue_db()?;
        let lease = WorkspaceLease::acquire(root.path())?;
        let history = History::open(&lease)?;
        let (SendReceipt::Queued(local), true) = History::enqueue(
            &lease,
            "b",
            "t",
            Some("key"),
            &"local".into(),
            FixturePeer::Local,
        )?
        else {
            panic!("missing queue receipt");
        };
        assert!(matches!(
            History::cancel_followup(&lease, "b", "t", &local.id, FixturePeer::Companion)?,
            QueueCancellation::Private
        ));
        assert!(matches!(
            History::cancel_followup(&lease, "b", "other", &local.id, FixturePeer::Local)?,
            QueueCancellation::Missing
        ));
        assert!(matches!(
            History::cancel_followup(&lease, "b", "t", &local.id, FixturePeer::Local)?,
            QueueCancellation::Removed
        ));
        assert!(matches!(
            History::cancel_followup(&lease, "b", "t", &local.id, FixturePeer::Local)?,
            QueueCancellation::Missing
        ));
        assert!(matches!(
            history.receipt("b", "t", "key")?,
            SendReceipt::Cancelled
        ));
        assert!(History::start_queued_turn(&lease, "b", "t", None)?.is_none());
        Ok(())
    }

    #[cfg(feature = "contract-fixture")]
    #[test]
    fn a_refused_direct_steer_enters_the_existing_queue_once() -> io::Result<()> {
        let (root, _db) = queue_db()?;
        let lease = WorkspaceLease::acquire(root.path())?;
        let history = History::open(&lease)?;
        History::enqueue(
            &lease,
            "b",
            "t",
            Some("earlier"),
            &"earlier".into(),
            FixturePeer::Local,
        )?;
        let Ok(batch) = History::claim_direct_steering(
            &lease,
            "b",
            "t",
            Some("now"),
            &"now".into(),
            FixturePeer::Companion,
        )?
        else {
            panic!("direct message should have no prior receipt");
        };
        let visible = || history.queued_chips(|bot, thread| bot == "b" && thread == "t");
        assert_eq!(visible()?["t"].as_array().expect("pending queue").len(), 1);
        assert!(matches!(
            history.receipt("b", "t", "now")?,
            SendReceipt::Unavailable
        ));

        assert!(History::finish_steering(&lease, "t", &batch, false)?.is_empty());
        let SendReceipt::Queued(queued) = history.receipt("b", "t", "now")? else {
            panic!("definite refusal should produce a queue receipt");
        };
        assert!(queued.visible_to(FixturePeer::Companion));
        assert_eq!(visible()?["t"][1]["queueId"], queued.id);
        assert_eq!(
            crate::workspace::companion_queues(&visible()?),
            json!({ "t": [queued.chip()] })
        );
        assert!(matches!(
            History::claim_direct_steering(&lease, "b", "t", Some("now"), &"now".into(), FixturePeer::Companion)?,
            Err(SendReceipt::Queued(retry)) if retry.id == queued.id
        ));
        let turn = History::start_queued_turn(&lease, "b", "t", None)?.expect("pending turn");
        assert_eq!(turn.prompt, "earlier\n\nnow");
        assert_eq!(turn.rows[1]["queueId"], queued.id);
        assert!(History::start_queued_turn(&lease, "b", "t", None)?.is_none());
        Ok(())
    }
}
