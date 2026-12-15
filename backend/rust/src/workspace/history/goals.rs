use super::{
    History, MAX_PAGE_BYTES, Reads, RowView, error, known_thread, message_limit, params, read_rows,
    sql,
};
use axum::Json;
use axum::extract::{Extension, Path, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header::CACHE_CONTROL};
use axum::response::{IntoResponse, Response};
use rusqlite::{OptionalExtension, TransactionBehavior, types::Value as SqlValue};
use serde::Serialize;
use serde_json::Value;
use std::io;

const STARTED_AT: &str = "COALESCE(json_extract(json, '$.goalRun.startedAt'), at)";

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct GoalPage {
    messages: Vec<Value>,
    next_before: Option<String>,
}

impl History {
    fn goals(
        &self,
        thread: &str,
        limit: usize,
        before: Option<&str>,
    ) -> io::Result<Option<GoalPage>> {
        let mut connection = self.database.lock().expect("message database lock");
        let Some(db) = connection.as_mut() else {
            return Ok(before.is_none().then(GoalPage::default));
        };
        let tx = sql(db.transaction_with_behavior(TransactionBehavior::Deferred))?;
        let order = format!("ORDER BY {STARTED_AT} DESC, at DESC, id DESC");
        let mut budget = MAX_PAGE_BYTES;
        let rows = if let Some(id) = before {
            let Some((started_at, at)) = sql(tx
                .query_row(
                    &format!(
                        "SELECT {STARTED_AT}, at FROM messages
                         WHERE thread_id = ?1 AND id = ?2 AND kind = 'goal.run'"
                    ),
                    (thread, id),
                    |row| Ok((row.get::<_, SqlValue>(0)?, row.get::<_, SqlValue>(1)?)),
                )
                .optional())?
            else {
                return Ok(None);
            };
            read_rows(
                &tx,
                &format!(
                    "AND kind = 'goal.run' AND {STARTED_AT} <= ?2
                     AND ({STARTED_AT}, at, id) < (?2, ?3, ?4) {order} LIMIT ?5"
                ),
                params![thread, started_at, at, id, limit + 1],
                limit,
                &mut budget,
                RowView::Full,
            )?
        } else {
            read_rows(
                &tx,
                &format!("AND kind = 'goal.run' {order} LIMIT ?2"),
                params![thread, limit + 1],
                limit,
                &mut budget,
                RowView::Full,
            )?
        };
        let next_before = rows
            .extra_id
            .and_then(|_| rows.messages.last()?.get("id")?.as_str().map(str::to_owned));
        Ok(Some(GoalPage {
            messages: rows.messages,
            next_before,
        }))
    }
}

pub(super) async fn get(
    State(reads): State<Reads>,
    Path(thread): Path<String>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    companion: Option<Extension<super::super::CompanionRead>>,
) -> Response {
    let peer = match super::super::workspace_reader(&reads.app, &headers, companion) {
        Ok(peer) => peer,
        Err(refusal) => return *refusal,
    };
    let mut response = get_for_peer(reads, thread, query, peer).await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    response
}

async fn get_for_peer(
    reads: Reads,
    thread: String,
    query: Option<String>,
    peer: super::super::ReadGrant,
) -> Response {
    let visible = || {
        peer.visibility(
            &reads
                .app
                .workspace
                .state
                .lock()
                .expect("workspace lock")
                .snapshot,
        )
        .thread(&thread)
    };
    if !known_thread(&reads, &thread) || !visible() {
        return error(StatusCode::NOT_FOUND, "no such conversation");
    }
    let params = url::form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes());
    let limit = match params.clone().find(|(key, _)| key == "limit") {
        None => 50,
        Some((_, raw)) => match message_limit(&raw).filter(|&value| value > 0) {
            Some(limit) => limit,
            None => {
                return error(
                    StatusCode::BAD_REQUEST,
                    "limit must be a positive whole number",
                );
            }
        },
    };
    let before = params
        .filter_map(|(key, value)| (key == "before").then(|| value.into_owned()))
        .next();
    let Some(permit) = reads.slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let history = reads.history.clone();
    let query_thread = thread.clone();
    let page = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        history.goals(&query_thread, limit, before.as_deref())
    })
    .await;
    if !visible() {
        return error(StatusCode::NOT_FOUND, "no such conversation");
    }
    match page {
        Ok(Ok(Some(mut page))) => {
            if peer.companion() {
                page.messages.iter_mut().for_each(super::super::scrub);
            }
            peer.response(Json(page).into_response())
        }
        Ok(Ok(None)) => error(StatusCode::NOT_FOUND, "no such goal"),
        _ => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "couldn't read those goals",
        ),
    }
}
