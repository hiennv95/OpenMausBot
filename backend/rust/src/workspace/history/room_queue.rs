use super::{
    queue::{append_interrupted_notice, recovered_queue_rows},
    room_turn::{Steered, room_request},
    *,
};
use omb_backend::companion::direct::origin::MESSAGE_BODY_LIMIT;

const MAX_BATCH: usize = 30;
const COALESCE_GAP_MS: u64 = 120_000;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(in crate::workspace) struct RoomQueued {
    pub id: String,
    pub text: String,
    pub queued_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    send_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    mentions: Vec<String>,
    mode: Chat,
    #[serde(default)]
    trigger: Usage,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Chat {
    Chat,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
enum Usage {
    #[default]
    Owner,
}

pub(in crate::workspace) struct RoomStart {
    pub turn: RoomTurn,
    pub rows: Vec<Value>,
    pub prompt: String,
}

pub(in crate::workspace) enum RoomRoute {
    Record,
    Speak(Value),
}

pub(in crate::workspace) enum RoomDrain {
    Recorded(Vec<Value>),
    Start(RoomStart),
}

pub(in crate::workspace) enum RoomSteerClaim {
    NotHead(RoomLine),
    Deferred,
    AddressedElsewhere,
    Ready(RoomBatch),
}

/// Where a queued line stands when it is not the one a steer can take now.
pub(in crate::workspace) enum RoomLine {
    Head,
    Steering,
    Ahead,
    Interrupted,
    Unconfirmed(Value),
    Delivered,
    Missing,
}

pub(in crate::workspace) struct RoomBatch(Vec<RoomQueued>);

impl RoomBatch {
    pub fn lines(&self) -> impl Iterator<Item = (&str, &[String])> {
        self.0
            .iter()
            .map(|item| (item.text.as_str(), item.mentions.as_slice()))
    }

    pub fn prompt(&self) -> String {
        self.0
            .iter()
            .map(|item| item.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    fn mentions(&self) -> Vec<String> {
        self.0
            .iter()
            .flat_map(|item| item.mentions.iter().cloned())
            .collect()
    }

    fn commit(
        &self,
        tx: &Connection,
        thread: &str,
        steered: Option<Steered>,
    ) -> io::Result<Vec<Value>> {
        self.0
            .iter()
            .map(|item| {
                let row = room_request(
                    tx,
                    thread,
                    &item.text,
                    item.send_id.as_deref(),
                    Some(&item.id),
                    steered,
                )?;
                sql(tx.execute("DELETE FROM chat_followups WHERE id = ?1", [&item.id]))?;
                Ok(row)
            })
            .collect()
    }
}

fn line_standing(db: &Connection, room: &str, thread: &str, queue: &str) -> io::Result<RoomLine> {
    let status: Option<String> = sql(db
        .query_row(
            "SELECT status FROM chat_followups
             WHERE kind = 'channel' AND owner_id = ?1 AND thread_id = ?2 AND id = ?3",
            (room, thread, queue),
            |row| row.get(0),
        )
        .optional())?;
    match status.as_deref() {
        Some("pending") if head_id(db, room, thread)?.as_deref() == Some(queue) => {
            return Ok(RoomLine::Head);
        }
        Some("pending") => return Ok(RoomLine::Ahead),
        Some("dispatching") => return Ok(RoomLine::Steering),
        Some("interrupted") => return Ok(RoomLine::Interrupted),
        _ => (),
    }
    let mut stmt = sql(db.prepare(
        "SELECT role, kind, json FROM messages
         WHERE thread_id = ?1 AND json_extract(json, '$.queueId') = ?2",
    ))?;
    let mut rows = sql(stmt.query((thread, queue)))?;
    let (mut line, mut notice) = (None, false);
    while let Some(row) = sql(rows.next())? {
        let (role, kind, raw): (String, String, String) =
            (sql(row.get(0))?, sql(row.get(1))?, sql(row.get(2))?);
        if role == "user" {
            line = Some(serde_json::from_str::<Value>(&raw)?);
        }
        notice |= kind == "activity";
    }
    Ok(match line {
        None => RoomLine::Missing,
        Some(line) if line["steerUnconfirmed"] == true => RoomLine::Unconfirmed(line),
        Some(_) if notice => RoomLine::Interrupted,
        Some(_) => RoomLine::Delivered,
    })
}

fn head_id(db: &Connection, room: &str, thread: &str) -> io::Result<Option<String>> {
    sql(db
        .query_row(
            "SELECT id FROM chat_followups
         WHERE kind = 'channel' AND owner_id = ?1 AND thread_id = ?2 AND status = 'pending'
         ORDER BY rowid LIMIT 1",
            (room, thread),
            |row| row.get(0),
        )
        .optional())
}

fn head_batch(db: &Connection, room: &str, thread: &str) -> io::Result<RoomBatch> {
    let mut stmt = sql(db.prepare(
        "SELECT id, payload FROM chat_followups
         WHERE kind = 'channel' AND owner_id = ?1 AND thread_id = ?2 AND status = 'pending'
         ORDER BY rowid LIMIT ?3",
    ))?;
    let mut query = sql(stmt.query((room, thread, MAX_BATCH)))?;
    let mut batch: Vec<RoomQueued> = Vec::new();
    while let Some(row) = sql(query.next())? {
        let id: String = sql(row.get(0))?;
        let payload: String = sql(row.get(1))?;
        let Some(item) = RoomQueued::decode(&id, &payload) else {
            break;
        };
        if batch.last().is_some_and(|last| {
            item.queued_at
                .checked_sub(last.queued_at)
                .is_none_or(|gap| gap > COALESCE_GAP_MS)
        }) {
            break;
        }
        batch.push(item);
    }
    Ok(RoomBatch(batch))
}

impl RoomQueued {
    pub(super) fn decode(id: &str, raw: &str) -> Option<Self> {
        let row: Self = serde_json::from_str(raw).ok()?;
        (row.id == id
            && row.text.len() <= MESSAGE_BODY_LIMIT
            && !row.text.contains('\0')
            && row.mentions.len() <= 20
            && row.mentions.iter().all(|id| {
                !id.is_empty()
                    && id.len() <= 128
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            }))
        .then_some(row)
    }
}

impl History {
    pub(in crate::workspace) fn enqueue_room(
        lease: &WorkspaceLease,
        room: &str,
        thread: &str,
        text: String,
        mentions: Vec<String>,
        send_id: Option<&str>,
    ) -> io::Result<RoomQueued> {
        write_messages(lease, |tx| {
            let item = RoomQueued {
                id: uuid::Uuid::new_v4().to_string(),
                text,
                queued_at: now_ms()?,
                send_id: send_id.map(str::to_owned),
                mentions,
                mode: Chat::Chat,
                trigger: Usage::Owner,
            };
            sql(tx.execute(
                "INSERT INTO chat_followups (id, kind, owner_id, thread_id, send_id, status, payload)
                 VALUES (?1, 'channel', ?2, ?3, ?4, 'pending', ?5)",
                (&item.id, room, thread, send_id, serde_json::to_string(&item)?),
            ))?;
            Ok(item)
        })
    }

    pub(in crate::workspace) fn cancel_room_queue(
        lease: &WorkspaceLease,
        room: &str,
        queue: &str,
    ) -> io::Result<QueueCancellation> {
        write_messages(lease, |tx| {
            let payload: Option<String> = sql(tx
                .query_row(
                    "SELECT payload FROM chat_followups
                 WHERE kind = 'channel' AND owner_id = ?1 AND id = ?2 AND status = 'pending'",
                    (room, queue),
                    |row| row.get(0),
                )
                .optional())?;
            let Some(payload) = payload else {
                return Ok(QueueCancellation::Missing);
            };
            if RoomQueued::decode(queue, &payload).is_none() {
                return Ok(QueueCancellation::Private);
            }
            sql(tx.execute(
                "UPDATE chat_followups SET status = 'cancelled', payload = '{\"text\":\"\"}'
                 WHERE id = ?1",
                [queue],
            ))?;
            Ok(QueueCancellation::Removed)
        })
    }

    pub(in crate::workspace) fn recover_room_steers(
        &self,
        lease: &WorkspaceLease,
        owns_thread: impl Fn(&str, &str) -> bool,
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
            let mut stmt = sql(tx.prepare(
                "SELECT id, owner_id, thread_id, payload FROM chat_followups
                 WHERE kind = 'channel' AND status IN ('dispatching', 'interrupted') ORDER BY rowid",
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
            let mut changed = false;
            for (id, room, thread, raw) in claims {
                if !owns_thread(&room, &thread) {
                    continue;
                }
                let Some(item) = RoomQueued::decode(&id, &raw) else {
                    continue;
                };
                let (accepted, notice) = recovered_queue_rows(tx, &thread, &id)?;
                if !accepted {
                    room_request(
                        tx,
                        &thread,
                        &item.text,
                        item.send_id.as_deref(),
                        Some(&id),
                        None,
                    )?;
                }
                if !notice {
                    append_interrupted_notice(tx, &thread, &id, now_ms()?)?;
                }
                sql(tx.execute("DELETE FROM chat_followups WHERE id = ?1", [&id]))?;
                changed = true;
            }
            Ok(changed)
        })
    }

    pub(in crate::workspace) fn pending_room_threads(&self) -> io::Result<Vec<(String, String)>> {
        let guard = self.database.lock().expect("message database lock");
        let Some(db) = guard.as_ref() else {
            return Ok(Vec::new());
        };
        let mut stmt = sql(db.prepare(
            "SELECT owner_id, thread_id FROM chat_followups WHERE kind = 'channel' AND status = 'pending'
             GROUP BY owner_id, thread_id ORDER BY min(rowid)",
        ))?;
        let rows = sql(stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?))))?;
        sql(rows.collect::<Result<Vec<_>, _>>())
    }

    pub(in crate::workspace) fn drain_room_queue(
        lease: &WorkspaceLease,
        room: &str,
        thread: String,
        route: impl FnOnce(&str, &[String]) -> Option<RoomRoute>,
    ) -> io::Result<Option<RoomDrain>> {
        write_messages(lease, |tx| {
            let batch = head_batch(tx, room, &thread)?;
            if batch.0.is_empty() {
                return Ok(None);
            }
            let prompt = batch.prompt();
            let Some(route) = route(&prompt, &batch.mentions()) else {
                return Ok(None);
            };
            let rows = batch.commit(tx, &thread, None)?;
            match route {
                RoomRoute::Record => Ok(Some(RoomDrain::Recorded(rows))),
                RoomRoute::Speak(speaker) => {
                    let turn = RoomTurn::new(tx, thread, speaker)?;
                    Ok(Some(RoomDrain::Start(RoomStart { turn, rows, prompt })))
                }
            }
        })
    }

    pub(in crate::workspace) fn room_line(
        &self,
        room: &str,
        thread: &str,
        queue: &str,
    ) -> io::Result<RoomLine> {
        let guard = self.database.lock().expect("message database lock");
        let Some(db) = guard.as_ref() else {
            return Ok(RoomLine::Missing);
        };
        line_standing(db, room, thread, queue)
    }

    pub(in crate::workspace) fn claim_room_steer(
        lease: &WorkspaceLease,
        room: &str,
        thread: &str,
        queue: &str,
        addressed_to_speaker: impl FnOnce(&RoomBatch) -> Option<usize>,
    ) -> io::Result<RoomSteerClaim> {
        write_messages(lease, |tx| {
            match line_standing(tx, room, thread, queue)? {
                RoomLine::Head => (),
                standing => return Ok(RoomSteerClaim::NotHead(standing)),
            }
            let mut batch = head_batch(tx, room, thread)?;
            if batch.0.is_empty() {
                return Ok(RoomSteerClaim::Deferred);
            }
            match addressed_to_speaker(&batch) {
                Some(0) => return Ok(RoomSteerClaim::AddressedElsewhere),
                Some(leading) => batch.0.truncate(leading),
                None => return Ok(RoomSteerClaim::Deferred),
            }
            for item in &batch.0 {
                sql(tx.execute(
                    "UPDATE chat_followups SET status = 'dispatching' WHERE id = ?1",
                    [&item.id],
                ))?;
            }
            Ok(RoomSteerClaim::Ready(batch))
        })
    }

    pub(in crate::workspace) fn finish_room_steer(
        lease: &WorkspaceLease,
        thread: &str,
        batch: RoomBatch,
        steered: Option<Steered>,
    ) -> io::Result<Vec<Value>> {
        write_messages(lease, |tx| {
            if steered.is_some() {
                return batch.commit(tx, thread, steered);
            }
            for item in batch.0 {
                sql(tx.execute(
                    "UPDATE chat_followups SET status = 'pending' WHERE id = ?1",
                    [&item.id],
                ))?;
            }
            Ok(Vec::new())
        })
    }
}
