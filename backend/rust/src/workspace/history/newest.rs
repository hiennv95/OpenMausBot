use super::{History, sql};
use rusqlite::types::ValueRef;
use std::collections::HashMap;
use std::io;

pub(in crate::workspace) enum Newest {
    Message,
    Ordering,
    PersonLine,
}

impl Newest {
    fn filter(&self) -> (&'static str, &'static str) {
        match self {
            Self::Message => ("at", ""),
            Self::Ordering => (
                "COALESCE(json_extract(json, '$.turnCompletedAt'), at)",
                "AND ((role = 'user' AND json_extract(json, '$.peerAsk') IS NULL) OR (role = 'bot' AND kind = 'text'
                  AND (json_extract(json, '$.turnTerminal') = 1 OR json_extract(json, '$.turnId') IS NULL)))",
            ),
            Self::PersonLine => (
                "at",
                "AND role = 'user' AND kind = 'text' AND json_extract(json, '$.sendId') IS NOT NULL
                  AND json_extract(json, '$.peerAsk') IS NULL AND json_extract(json, '$.relayed') IS NULL",
            ),
        }
    }
}

impl History {
    pub(in crate::workspace) fn newest_ats(
        &self,
        threads: &[&str],
        newest: Newest,
    ) -> io::Result<HashMap<String, f64>> {
        let guard = self.database.lock().expect("message database lock");
        let Some(db) = guard.as_ref() else {
            return Ok(HashMap::new());
        };
        let (at, filter) = newest.filter();
        let query = format!(
            "SELECT value, (SELECT MAX({at}) FROM messages WHERE thread_id = value {filter}) FROM json_each(?1)"
        );
        let ids = serde_json::to_string(threads)?;
        let mut statement = sql(db.prepare(&query))?;
        let mut rows = sql(statement.query([ids]))?;
        let mut out = HashMap::new();
        while let Some(row) = sql(rows.next())? {
            let at = match sql(row.get_ref(1))? {
                ValueRef::Integer(at) => at as f64,
                ValueRef::Real(at) if at.is_finite() => at,
                _ => continue,
            };
            out.insert(sql(row.get::<_, String>(0))?, at);
        }
        Ok(out)
    }

    pub(in crate::workspace) fn has_legacy_transcript(&self, thread: &str) -> io::Result<bool> {
        super::exists(&self.directory.join(format!("messages-{thread}.json")))
    }
}
