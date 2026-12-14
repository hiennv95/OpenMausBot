use super::{History, Reads, error, sql};
use axum::Json;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde_json::{Value, json};
use std::io;

const FIRST_CHARS: i64 = 400;
const LATEST_CHARS: i64 = 200;
const LATEST_LINES: i64 = 2;
const REPLIERS: i64 = 5;

const SELECT: &str = "
WITH RECURSIVE siblings(parent) AS (
    SELECT CASE json_type(json, '$.parentId')
             WHEN 'null' THEN '' WHEN 'text' THEN json_extract(json, '$.parentId') END AS parent
      FROM messages WHERE thread_id = ?1 AND role = 'user' AND kind = 'text'
        AND json_extract(json, '$.peerAsk') IS NULL
    GROUP BY 1 HAVING parent IS NOT NULL AND count(*) > 1 LIMIT 1
), path(id) AS (
    SELECT active_leaf_id FROM thread_state WHERE thread_id = ?1
      AND active_leaf_id IS NOT NULL AND EXISTS (SELECT 1 FROM siblings)
    UNION
    SELECT json_extract(m.json, '$.parentId') FROM path
      JOIN messages m ON m.thread_id = ?1 AND m.id = path.id
      WHERE json_extract(m.json, '$.parentId') IS NOT NULL
), lines AS MATERIALIZED (
    SELECT rowid AS row, at, role, json_extract(json, '$.from.botId') AS bot,
      json_extract(json, '$.sender.id') AS sender, json_extract(json, '$.sender.name') AS name
    FROM messages WHERE thread_id = ?1 AND (
      (role = 'user' AND json_extract(json, '$.peerAsk') IS NULL AND kind = 'text'
        AND json_extract(json, '$.aside') IS NULL)
      OR (role = 'bot' AND kind = 'text' AND
        (json_extract(json, '$.turnTerminal') = 1 OR json_extract(json, '$.turnId') IS NULL))
    ) AND (NOT EXISTS (SELECT 1 FROM siblings) OR id IN (SELECT id FROM path))
), opening AS (
    SELECT * FROM lines ORDER BY row LIMIT 1
), latest AS (
    SELECT lines.* FROM lines, opening WHERE lines.row <> opening.row ORDER BY lines.row DESC LIMIT ?4
), speakers AS (
    SELECT lines.role, lines.bot, lines.sender, lines.name, max(lines.row) AS row, max(lines.at) AS at,
      count(*) - count(opening.row) AS replies
    FROM lines LEFT JOIN opening ON lines.row = opening.row
    GROUP BY lines.role, lines.bot, lines.sender, lines.name HAVING replies > 0
), repliers AS (
    SELECT * FROM speakers ORDER BY row DESC LIMIT ?5
)
SELECT 0 AS part, opening.row, opening.at, opening.role, opening.bot, opening.sender, opening.name,
       substr(messages.text, 1, ?2 + 1), (SELECT sum(replies) FROM speakers), (SELECT max(at) FROM speakers)
  FROM opening JOIN messages ON messages.rowid = opening.row
UNION ALL
SELECT 1, latest.row, latest.at, latest.role, latest.bot, latest.sender, latest.name,
       substr(messages.text, 1, ?3 + 1), NULL, NULL
  FROM latest JOIN messages ON messages.rowid = latest.row
UNION ALL
SELECT 2, row, at, role, bot, sender, name, NULL, NULL, NULL FROM repliers
ORDER BY part, 2";

#[derive(Serialize)]
struct RoomSummaries {
    threads: Vec<Summary>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    thread_id: String,
    first: Option<Value>,
    replies: u64,
    last_reply_at: Option<i64>,
    repliers: Vec<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    latest: Vec<Value>,
}

impl History {
    fn room_summaries(&self, threads: Vec<String>) -> io::Result<Vec<Summary>> {
        let guard = self.database.lock().expect("message database lock");
        let tx = guard
            .as_ref()
            .map(|db| sql(db.unchecked_transaction()))
            .transpose()?;
        let mut statement = tx
            .as_ref()
            .map(|tx| sql(tx.prepare_cached(SELECT)))
            .transpose()?;
        threads
            .into_iter()
            .map(|thread_id| {
                let mut summary = Summary {
                    thread_id,
                    first: None,
                    replies: 0,
                    last_reply_at: None,
                    repliers: Vec::new(),
                    latest: Vec::new(),
                };
                if let Some(statement) = &mut statement {
                    let mut rows = sql(statement.query((
                        &summary.thread_id, FIRST_CHARS, LATEST_CHARS, LATEST_LINES, REPLIERS,
                    )))?;
                    while let Some(row) = sql(rows.next())? {
                        let part = sql(row.get::<_, i64>(0))?;
                        let role = sql(row.get::<_, String>(3))?;
                        let bot = sql(row.get::<_, Option<String>>(4))?;
                        let speaker = match bot.filter(|id| role == "bot" && !id.is_empty()) {
                            Some(id) => json!({ "botId": id }),
                            None => {
                                let mut person = serde_json::Map::new();
                                for (key, index) in [("id", 5), ("name", 6)] {
                                    if let Some(value) = sql(row.get::<_, Option<String>>(index))?.filter(|s| !s.is_empty()) {
                                        person.insert(key.into(), Value::String(value));
                                    }
                                }
                                json!({ "person": person })
                            }
                        };
                        if part == 2 {
                            summary.repliers.push(speaker);
                            continue;
                        }
                        let limit = if part == 0 { FIRST_CHARS } else { LATEST_CHARS };
                        let mut text = sql(row.get::<_, Option<String>>(7))?.unwrap_or_default();
                        let clipped = text.char_indices().nth(limit as usize).map(|(index, _)| index);
                        if let Some(index) = clipped {
                            text.truncate(index);
                        }
                        let mut line = json!({ "text": text, "speaker": speaker, "at": sql(row.get::<_, i64>(2))? });
                        if clipped.is_some() {
                            line["clipped"] = Value::Bool(true);
                        }
                        if part == 0 {
                            summary.first = Some(line);
                            summary.replies = sql(row.get::<_, Option<u64>>(8))?.unwrap_or_default();
                            summary.last_reply_at = sql(row.get(9))?;
                        } else {
                            summary.latest.push(line);
                        }
                    }
                    summary.repliers.reverse();
                }
                Ok(summary)
            })
            .collect()
    }
}

pub(super) async fn get(
    State(reads): State<Reads>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    companion: Option<axum::Extension<super::super::CompanionRead>>,
) -> Response {
    let grant = match super::super::workspace_reader(&reads.app, &headers, companion) {
        Ok(grant) => grant,
        Err(refusal) => return *refusal,
    };
    let archived = query.as_deref().is_some_and(|query| {
        url::form_urlencoded::parse(query.as_bytes())
            .find(|(key, _)| key == "archived")
            .is_some_and(|(_, value)| value == "1")
    });
    let threads = {
        let state = reads.app.workspace.state.lock().expect("workspace lock");
        if !grant.visibility(&state.snapshot).group(&id) {
            return error(StatusCode::NOT_FOUND, "no such room");
        }
        let Some(room) = state.snapshot["groups"]
            .as_array()
            .expect("validated rooms")
            .iter()
            .find(|room| room["id"] == id && room["dm"] != true)
        else {
            return error(StatusCode::NOT_FOUND, "no such room");
        };
        room["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|task| archived || super::super::projection::is_open(task))
            .filter_map(|task| task["threadId"].as_str().map(str::to_owned))
            .collect()
    };
    let Some(permit) = reads.slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        reads.history.room_summaries(threads)
    })
    .await
    {
        Ok(Ok(threads)) => {
            if !grant
                .visibility(
                    &reads
                        .app
                        .workspace
                        .state
                        .lock()
                        .expect("workspace lock")
                        .snapshot,
                )
                .group(&id)
            {
                return error(StatusCode::NOT_FOUND, "no such room");
            }
            grant.response(Json(RoomSummaries { threads }).into_response())
        }
        _ => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "couldn't read room threads",
        ),
    }
}
