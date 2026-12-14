use super::*;

pub(in crate::workspace) struct RoomTurn {
    pub thread: String,
    pub id: String,
    pub started_at: u64,
    pub created_at: String,
    pub speaker: Value,
}

impl History {
    pub(in crate::workspace) fn room_receipt(
        &self,
        room: &str,
        thread: &str,
        send_id: &str,
    ) -> io::Result<SendReceipt> {
        let guard = self.database.lock().expect("message database lock");
        let db = guard
            .as_ref()
            .ok_or_else(|| io::Error::other("messages database is absent"))?;
        read_receipt(db, ReceiptOwner::Room(room), thread, send_id)
    }

    pub(in crate::workspace) fn record_room_message(
        lease: &WorkspaceLease,
        thread: &str,
        text: &str,
        send_id: Option<&str>,
    ) -> io::Result<Value> {
        write_messages(lease, |tx| {
            room_request(tx, thread, text, send_id, None, false)
        })
    }

    pub(in crate::workspace) fn start_room_turn(
        lease: &WorkspaceLease,
        thread: String,
        speaker: Value,
        text: &str,
        send_id: Option<&str>,
    ) -> io::Result<(RoomTurn, Value)> {
        write_messages(lease, |tx| {
            let turn = RoomTurn::new(tx, thread, speaker)?;
            let row = room_request(tx, &turn.thread, text, send_id, None, false)?;
            Ok((turn, row))
        })
    }

    pub(in crate::workspace) fn continue_room_round(
        lease: &WorkspaceLease,
        thread: String,
        speaker: Value,
    ) -> io::Result<RoomTurn> {
        write_messages(lease, |tx| RoomTurn::new(tx, thread, speaker))
    }

    pub(in crate::workspace) fn room_round_history(&self, thread: &str) -> io::Result<Vec<Value>> {
        let guard = self.database.lock().expect("message database lock");
        let db = guard.as_ref().ok_or_else(|| io::Error::other("messages database is absent"))?;
        let mut budget = MAX_PAGE_BYTES;
        let mut batch = read_rows(
            db,
            "AND ((kind = 'text' AND text <> '')
              OR (kind = 'digest' AND json_type(json, '$.digest') = 'object'))
              AND NOT (
                role = 'bot' AND kind = 'text'
                AND json_extract(json, '$.turnId') IS NOT NULL
                AND coalesce(json_extract(json, '$.turnTerminal'), 0) = 0
                AND coalesce(json_array_length(json, '$.attachments'), 0) = 0
                AND EXISTS (SELECT 1 FROM messages AS summary
                  WHERE summary.thread_id = ?1 AND summary.kind = 'digest'
                  AND json_extract(summary.json, '$.turnId') = json_extract(messages.json, '$.turnId'))
              )
              ORDER BY rowid DESC LIMIT 30",
            [thread],
            30,
            &mut budget,
            RowView::Full,
        )?;
        batch.messages.reverse();
        Ok(batch.messages)
    }

}

impl RoomTurn {
    pub(super) fn new(tx: &Connection, thread: String, mut speaker: Value) -> io::Result<Self> {
        let at = now_ms()?;
        speaker["since"] = json!(at);
        Ok(Self {
            thread,
            id: uuid::Uuid::new_v4().to_string(),
            started_at: at,
            created_at: timestamp(tx, at)?,
            speaker,
        })
    }

    pub(in crate::workspace) fn append(
        &self,
        lease: &WorkspaceLease,
        reply: &str,
    ) -> io::Result<Value> {
        write_messages(lease, |tx| {
            let at = now_ms()?;
            let id = uuid::Uuid::new_v4().to_string();
            let row = json!({
                "id": id, "at": at, "parentId": active_leaf(tx, &self.thread)?,
                "role": "bot", "kind": "text", "text": reply, "turnId": self.id,
                "itemId": format!("text-{}", uuid::Uuid::new_v4()), "from": self.speaker,
            });
            insert_text(tx, &self.thread, &id, at, "bot", reply, &row)?;
            set_leaf(tx, &self.thread, &id)?;
            Ok(row)
        })
    }

    pub(in crate::workspace) fn settle(
        &self,
        lease: &WorkspaceLease,
        outcome: Option<&LiveOutcome>,
    ) -> io::Result<(Option<Value>, Value)> {
        write_messages(lease, |tx| {
            let at = now_ms()?;
            let leaf = active_leaf(tx, &self.thread)?
                .ok_or_else(|| io::Error::other("missing room turn leaf"))?;
            let terminal = if let Some(mut reply) = self.last_reply(tx, &leaf)? {
                reply["turnTerminal"] = json!(true);
                reply["turnCompletedAt"] = json!(at);
                reply["turnSucceeded"] = json!(matches!(outcome, Some(LiveOutcome::Answered(_))));
                update_message(tx, &self.thread, &reply)?;
                Some(reply)
            } else {
                None
            };
            let reply = reply_excerpt(
                terminal
                    .as_ref()
                    .and_then(|row| row["text"].as_str())
                    .unwrap_or(""),
            );
            let mut text = "[digest] · no tool activity observed in this turn".to_owned();
            if !reply.is_empty() {
                text.push_str(" · reply: ");
                text.push_str(&reply);
            }
            let id = uuid::Uuid::new_v4().to_string();
            let mut digest = json!({
                "id": id, "at": at, "parentId": leaf, "role": "bot", "kind": "digest",
                "text": text, "turnId": self.id, "from": self.speaker,
                "digest": {
                    "turnId": self.id, "botId": self.speaker["botId"], "threadId": self.thread,
                    "at": at, "durationMs": at.saturating_sub(self.started_at),
                    "tools": [], "toolCalls": 0, "memory": [], "reply": reply, "hookCoverage": "none",
                },
            });
            if let Some(LiveOutcome::Answered(completion)) = outcome
                && let Some(usage) = &completion.usage
            {
                digest["digest"]["usage"] = json!({
                    "input": usage.input, "output": usage.output, "costUsd": completion.cost,
                });
            }
            if matches!(outcome, Some(LiveOutcome::Stopped)) {
                digest["digest"]["usage"] = json!({ "input": 0, "output": 0, "costUsd": 0 });
            }
            insert_live_summary(tx, &self.thread, &digest)?;
            set_leaf(tx, &self.thread, &id)?;
            Ok((terminal, digest))
        })
    }
    fn last_reply(&self, tx: &Connection, leaf: &str) -> io::Result<Option<Value>> {
        let mut next = Some(leaf.to_owned());
        let mut child = None;
        let mut message =
            sql(tx.prepare("SELECT rowid, json FROM messages WHERE thread_id = ?1 AND id = ?2"))?;
        while let Some(id) = next {
            let (rowid, raw): (i64, String) =
                sql(message.query_row((&self.thread, id), |row| Ok((row.get(0)?, row.get(1)?))))?;
            if child.is_some_and(|child| rowid >= child) {
                return Err(io::Error::other("room turn ancestry is out of order"));
            }
            let row: Value = serde_json::from_str(&raw)?;
            if row["role"] == "bot" && row["kind"] == "text" && row["turnId"] == self.id {
                return Ok(Some(row));
            }
            child = Some(rowid);
            next = if row["role"] == "user" && row["steered"] == true {
                row["parentId"].as_str().map(str::to_owned)
            } else {
                None
            };
        }
        Ok(None)
    }
}

pub(super) fn room_request(
    tx: &Connection,
    thread: &str,
    text: &str,
    send_id: Option<&str>,
    queue_id: Option<&str>,
    steered: bool,
) -> io::Result<Value> {
    let id = uuid::Uuid::new_v4().to_string();
    let at = now_ms()?;
    let mut row = json!({
        "id": id, "at": at, "parentId": active_leaf(tx, thread)?,
        "role": "user", "kind": "text", "text": text, "channelMode": "chat",
    });
    if let Some(send_id) = send_id {
        row["sendId"] = json!(send_id);
    }
    if let Some(queue_id) = queue_id {
        row["queueId"] = json!(queue_id);
    }
    if steered {
        row["steered"] = json!(true);
    }
    insert_text(tx, thread, &id, at, "user", text, &row)?;
    set_leaf(tx, thread, &id)?;
    Ok(row)
}
