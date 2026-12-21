use super::{
    DataContext, History, TurnText, insert_text, now_ms, set_leaf, sql, timestamp,
    within_message_budget, write_messages,
};
use omb_backend::{registry::invalidate_bot_thread_resume, workspace_lease::WorkspaceLease};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::io;

pub(in crate::workspace) struct EditSource {
    row: Value,
}

impl EditSource {
    pub(in crate::workspace) fn is_retry_of(&self, row: &Value, text: &str) -> bool {
        row["role"] == "user"
            && row["kind"] == "text"
            && row["text"] == text
            && row.get("replyToId") == self.row.get("replyToId")
            && row["parentId"] == self.row["parentId"]
            && (row.get("channelMode").is_none() || row["channelMode"] == "chat")
    }

    fn repeats(&self, text: &str) -> bool {
        self.row["text"]
            .as_str()
            .and_then(|original| crate::workspace::turn_text::typed_text(original).ok())
            == Some(text)
    }

    pub(in crate::workspace) fn requires_api_retry(&self, text: &str) -> bool {
        self.row["via"] == "api" && self.repeats(text)
    }

    /// The message this one answers, unless it is a reaction sent again unchanged.
    pub(in crate::workspace) fn reply_to(&self, text: &str) -> Option<&str> {
        self.row["replyToId"]
            .as_str()
            .filter(|_| self.row["reaction"].is_null() || self.row["text"] != text)
    }

    pub(in crate::workspace) fn retained_context(
        &self,
        text: &str,
    ) -> Result<Option<DataContext>, &'static str> {
        if self.row["text"] == text {
            DataContext::parse(self.row.get("dataContext"))
        } else {
            Ok(None)
        }
    }
}

impl History {
    pub(in crate::workspace) fn edit_source(
        &self,
        thread: &str,
        message: &str,
    ) -> io::Result<Option<EditSource>> {
        let guard = self.database.lock().expect("message database lock");
        let Some(db) = guard.as_ref() else {
            return Ok(None);
        };
        let raw: Option<String> = sql(db
            .query_row(
                "SELECT CASE WHEN json_type(m.json, '$.parentId') IS NULL THEN
                 json_set(m.json, '$.parentId', (
                     SELECT p.id FROM messages p WHERE p.thread_id = ?1 AND p.rowid < m.rowid
                     ORDER BY p.rowid DESC LIMIT 1
                 )) ELSE m.json END
             FROM messages m WHERE m.thread_id = ?1 AND m.id = ?2
               AND m.role = 'user' AND m.kind = 'text' AND length(CAST(m.json AS BLOB)) <= ?3",
                (thread, message, super::MAX_PAGE_BYTES),
                |row| row.get(0),
            )
            .optional())?;
        raw.map(|raw| {
            let row = serde_json::from_str(&raw)?;
            Ok(within_message_budget(&raw, &row).then_some(EditSource { row }))
        })
        .transpose()
        .map(Option::flatten)
    }

    pub(in crate::workspace) fn start_edit(
        lease: &WorkspaceLease,
        bot: &str,
        thread: &str,
        source: EditSource,
        text: &TurnText,
        send_id: Option<&str>,
    ) -> io::Result<(Value, String)> {
        write_messages(lease, |tx| {
            let at = now_ms()?;
            let id = uuid::Uuid::new_v4().to_string();
            let mut row = json!({
                "id": id, "at": at, "parentId": source.row["parentId"], "role": "user",
                "kind": "text", "text": text.text, "requestPending": true,
            });
            if let Some(reply) = source.row.get("replyToId") {
                row["replyToId"] = reply.clone();
            }
            if source.row["text"] == text.text
                && let Some(reaction) = source.row.get("reaction")
            {
                row["reaction"] = reaction.clone();
            }
            if source.row["automated"] == true && source.repeats(&text.text) {
                row["automated"] = json!(true);
                if let Some(wait) = source.row["waitId"].as_str().filter(|id| !id.is_empty()) {
                    row["waitId"] = json!(wait);
                }
            }
            if let Some(send_id) = send_id {
                row["sendId"] = json!(send_id);
            }
            text.apply_to(&mut row);
            insert_text(tx, thread, &id, at, "user", &text.text, &row)?;
            set_leaf(tx, thread, &id)?;
            invalidate_bot_thread_resume(lease, bot, thread)?;
            Ok((row, timestamp(tx, at)?))
        })
    }
}
