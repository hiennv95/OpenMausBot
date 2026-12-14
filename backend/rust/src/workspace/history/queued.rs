use super::{DataContext, History, sql};
use serde_json::{Value, json};
use std::io;

pub(super) struct QueueRow<'a> {
    pub text: &'a str,
    #[cfg(feature = "contract-fixture")]
    pub context: Option<DataContext>,
    pub at: u64,
    pub first: bool,
}

impl<'a> QueueRow<'a> {
    pub(super) fn read(payload: &'a Value) -> io::Result<Option<Self>> {
        if [
            "sender",
            "rowId",
            "reason",
            "blockedBy",
            "peerAsk",
            "aheadOfOthers",
            "via",
        ]
        .iter()
        .any(|field| payload.get(field).is_some_and(|value| !value.is_null()))
            || payload["unattended"] == true
        {
            return Ok(None);
        }
        let Some(text) = payload["text"].as_str() else {
            return Err(io::Error::other("queued text is absent"));
        };
        #[cfg(feature = "contract-fixture")]
        let Ok(context) = DataContext::parse(payload.get("dataContext")) else {
            return Ok(None);
        };
        #[cfg(not(feature = "contract-fixture"))]
        if DataContext::parse(payload.get("dataContext")).is_err() {
            return Ok(None);
        }
        Ok(Some(Self {
            text,
            #[cfg(feature = "contract-fixture")]
            context,
            at: payload["queuedAt"].as_u64().unwrap_or(0),
            first: payload["first"] == true,
        }))
    }
}

pub(super) fn queue_chip(id: &str, text: &str) -> Value {
    json!({ "queueId": id, "text": text })
}

pub(super) fn place<T>(queue: &mut Vec<T>, first: bool, item: T, queued_at: impl Fn(&T) -> u64) {
    let index = if first {
        queue
            .iter()
            .position(|other| queued_at(other) > queued_at(&item))
    } else {
        None
    };
    queue.insert(index.unwrap_or(queue.len()), item);
}

impl History {
    pub(in crate::workspace) fn queued_chips(
        &self,
        owns: impl Fn(&str, &str) -> bool,
    ) -> io::Result<Value> {
        let guard = self.database.lock().expect("message database lock");
        let Some(db) = guard.as_ref() else {
            return Ok(json!({}));
        };
        let mut stmt = sql(db.prepare(
            "SELECT owner_id, thread_id, id, payload FROM chat_followups
             WHERE kind = 'bot' AND status = 'pending' ORDER BY rowid",
        ))?;
        let mut rows = sql(stmt.query([]))?;
        let mut queues = std::collections::BTreeMap::<String, Vec<(u64, Value)>>::new();
        while let Some(row) = sql(rows.next())? {
            let owner: String = sql(row.get(0))?;
            let thread: String = sql(row.get(1))?;
            if !owns(&owner, &thread) {
                continue;
            }
            let raw: String = sql(row.get(3))?;
            let id: String = sql(row.get(2))?;
            let payload = serde_json::from_str(&raw)?;
            let Some(QueueRow {
                text, at, first, ..
            }) = QueueRow::read(&payload)?
            else {
                continue;
            };
            place(
                queues.entry(thread).or_default(),
                first,
                (at, queue_chip(&id, text)),
                |entry| entry.0,
            );
        }
        Ok(Value::Object(
            queues
                .into_iter()
                .map(|(thread, queue)| {
                    (
                        thread,
                        Value::Array(queue.into_iter().map(|(_, chip)| chip).collect()),
                    )
                })
                .collect(),
        ))
    }
}
