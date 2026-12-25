use super::{History, MAX_PAGE_BYTES, MessageWriter, Reads, error, sql};
use crate::workspace::{CompanionRead, workspace_reader};
use axum::Json;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use omb_backend::workspace_lease::WorkspaceLease;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, Row};
use serde_json::{Value, json};
use std::io;

const FEED_LIMIT: usize = 500;

const DESKTOP_FEED: &str = "coalesce(recipient, '') = ''";

pub(in crate::workspace) enum NotificationEdit<'a> {
    ReadThread(&'a str),
    ReadOne(String),
    ReadAll,
    ClearBefore(f64),
}

fn recent(db: &Connection) -> io::Result<Option<String>> {
    let (exists, recipients): (bool, bool) = sql(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'notification_log'),
            EXISTS(SELECT 1 FROM pragma_table_info('notification_log') WHERE name = 'for_person')",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ))?;
    Ok(exists.then(|| {
        let recipient = if recipients { "for_person" } else { "NULL" };
        format!(
            "WITH recent AS (
                SELECT *, rowid AS position, {recipient} AS recipient FROM notification_log
                ORDER BY at DESC, rowid DESC LIMIT {FEED_LIMIT}
            )"
        )
    }))
}

impl History {
    pub(in crate::workspace) fn notifications(&self) -> io::Result<Vec<Value>> {
        let guard = self.database.lock().expect("message database lock");
        let Some(db) = guard.as_ref() else {
            return Ok(Vec::new());
        };
        let Some(recent) = recent(db)? else {
            return Ok(Vec::new());
        };
        let mut rows = sql(db.prepare(&format!(
            "{recent}
             SELECT id, at, kind, bot_id, bot_name, thread_id, title, body, read, group_id, avatar_url
             FROM recent WHERE {DESKTOP_FEED} ORDER BY at DESC, position DESC"
        )))?;
        let mut cursor = sql(rows.query([]))?;
        let mut result = Vec::new();
        let mut budget = MAX_PAGE_BYTES;
        while let Some(row) = sql(cursor.next())? {
            let value = wire_entry(row, budget)?;
            budget = budget
                .checked_sub(serde_json::to_vec(&value)?.len() + 1)
                .ok_or_else(too_large)?;
            result.push(value);
        }
        Ok(result)
    }
}

impl MessageWriter {
    pub(in crate::workspace) fn read_thread_notifications(
        &self,
        lease: &WorkspaceLease,
        thread: &str,
    ) -> io::Result<Vec<String>> {
        self.edit_notifications(lease, NotificationEdit::ReadThread(thread))
    }

    pub(in crate::workspace) fn edit_notifications(
        &self,
        lease: &WorkspaceLease,
        edit: NotificationEdit<'_>,
    ) -> io::Result<Vec<String>> {
        self.edit_listed_notifications(lease, edit, None)
    }

    /// `listed`: the ids one caller's list holds; none for a caller who sees the whole feed.
    pub(in crate::workspace) fn edit_listed_notifications(
        &self,
        lease: &WorkspaceLease,
        edit: NotificationEdit<'_>,
        listed: Option<&[String]>,
    ) -> io::Result<Vec<String>> {
        let listed = listed.map(serde_json::to_string).transpose()?;
        self.write(lease, |db| {
            let Some(recent) = recent(db)? else {
                return Ok(Vec::new());
            };
            let (filter, args): (&str, &[&dyn rusqlite::ToSql]) = match &edit {
                NotificationEdit::ReadThread(thread) => ("thread_id = ? AND read = 0", &[thread]),
                NotificationEdit::ReadOne(id) => ("id = ?", &[id]),
                NotificationEdit::ReadAll => ("read = 0", &[]),
                NotificationEdit::ClearBefore(at) => ("at < ?", &[at]),
            };
            let within = if listed.is_some() {
                " AND id IN (SELECT value FROM json_each(?))"
            } else {
                ""
            };
            let mut statement = sql(db.prepare(&format!(
                "{recent}
                 SELECT id FROM recent WHERE {DESKTOP_FEED} AND {filter}{within}
                 ORDER BY at DESC, position DESC"
            )))?;
            let mut bound: Vec<&dyn rusqlite::ToSql> = args.to_vec();
            if let Some(listed) = &listed {
                bound.push(listed);
            }
            let mut rows = sql(statement.query(bound.as_slice()))?;
            let mut ids = Vec::new();
            let mut budget = MAX_PAGE_BYTES;
            while let Some(row) = sql(rows.next())? {
                let id = bounded_text(row, 0, &mut budget)?.unwrap_or_default();
                ids.push(id.to_owned());
            }
            if !ids.is_empty() {
                let command = match edit {
                    NotificationEdit::ClearBefore(_) => {
                        "DELETE FROM notification_log
                        WHERE id IN (SELECT value FROM json_each(?))"
                    }
                    _ => {
                        "UPDATE notification_log SET read = 1
                        WHERE read = 0 AND id IN (SELECT value FROM json_each(?))"
                    }
                };
                sql(db.execute(command, [serde_json::to_string(&ids)?]))?;
            }
            Ok(ids)
        })
    }
}

fn bounded_text<'a>(
    row: &'a Row<'_>,
    index: usize,
    budget: &mut usize,
) -> io::Result<Option<&'a str>> {
    let value: Option<&str> = sql(row.get_ref(index).and_then(|value| {
        if value == rusqlite::types::ValueRef::Null {
            Ok(None)
        } else {
            value.as_str().map(Some).map_err(Into::into)
        }
    }))?;
    if let Some(value) = value {
        *budget = budget.checked_sub(value.len()).ok_or_else(too_large)?;
    }
    Ok(value)
}

fn wire_entry(row: &Row<'_>, mut budget: usize) -> io::Result<Value> {
    let mut text = |index| bounded_text(row, index, &mut budget);
    let at = match sql(row.get_ref(1))? {
        ValueRef::Real(at) => json!(at),
        _ => json!(sql(row.get::<_, i64>(1))?),
    };
    let mut entry = json!({
        "id": text(0)?, "at": at, "kind": text(2)?,
        "botId": text(3)?, "botName": text(4)?, "threadId": text(5)?,
        "title": text(6)?, "body": text(7)?, "read": sql(row.get::<_, i64>(8))? != 0,
    });
    for (column, key) in [(9, "groupId"), (10, "avatarUrl")] {
        if let Some(value) = text(column)?.filter(|value| !value.is_empty()) {
            entry[key] = json!(value);
        }
    }
    Ok(entry)
}

fn too_large() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "notification feed exceeds fixture budget",
    )
}

pub(super) async fn feed(
    State(reads): State<Reads>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
) -> Response {
    let grant = match workspace_reader(&reads.app, &headers, companion) {
        Ok(grant) => grant,
        Err(refusal) => return *refusal,
    };
    #[cfg(unix)]
    if let crate::workspace::ReadGrant::Session(session) = &grant
        && let Err(refusal) = session.require_client()
    {
        return *refusal;
    }
    let Some(permit) = reads.slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        reads.history.notifications()
    })
    .await
    {
        Ok(Ok(mut notifications)) => {
            let visible = grant.visibility(
                &reads
                    .app
                    .workspace
                    .state
                    .lock()
                    .expect("workspace lock")
                    .snapshot,
            );
            notifications.retain(|row| visible.listed(row));
            grant.response(Json(json!({ "notifications": notifications })).into_response())
        }
        _ => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "couldn't read notifications",
        ),
    }
}
