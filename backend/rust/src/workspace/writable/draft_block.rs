//! Saving the person's own version of a bot's draft block (pinned Node server/draft-block.ts).
use super::reactions::{publish, stored_row};
use super::{ConversationWrites, Gate};
use crate::workspace::CompanionRead;
use crate::workspace::history::search_text;
use crate::workspace::phone_history::{Needs, phone, read_limited};
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::any};
use omb_backend::js_data;
use omb_backend::template_privacy::redact_credentials;
use omb_backend::workspace_lease::WorkspaceLease;
use rusqlite::params;
use serde_json::{Value, json};
use std::io;

const TEXT_MAX: usize = 100_000;
const ID_MAX: usize = 200;
const BODY_MAX: usize = TEXT_MAX * 4 + 4_096;
const WANTED: &str = "Send threadId, messageId and text.";
const SESSION_GAP: &str =
    "Saving a draft from a signed-in session isn't available on this server yet.";

pub(in crate::workspace) fn router(writes: ConversationWrites) -> Router {
    Router::new()
        .route("/api/draft-block", any(save))
        .with_state(writes)
}

fn refuse(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn not_here() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "error": "That draft is not in this conversation.",
            "errorKey": "serverError.draftBlock.notHere",
        })),
    )
        .into_response()
}

#[derive(Debug, PartialEq, Eq)]
struct Save {
    thread: String,
    message: String,
    text: String,
}

impl Save {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let body: Value = omb_backend::json_input::from_slice(bytes).ok()?;
        let fields = body.as_object()?;
        let field = |name: &str, max: usize| {
            let text = fields.get(name)?.as_str()?;
            (text.encode_utf16().count() <= max).then(|| text.to_owned())
        };
        let thread = field("threadId", ID_MAX)?;
        let message = field("messageId", ID_MAX)?;
        let text = field("text", TEXT_MAX)?;
        (fields.len() == 3
            && !thread.is_empty()
            && !message.is_empty()
            && !js_data::trim(&text).is_empty())
        .then_some(Self {
            thread,
            message,
            text,
        })
    }
}

/// The message with the block's text replaced; none when it holds no draft block. Security: a credential the person
/// pasted into the draft is masked before it is stored, as Node masks it.
fn with_text(row: &Value, text: &str, now: u64) -> Option<Value> {
    let mut row = row.clone();
    let block = row.get_mut("draftBlock")?.as_object_mut()?;
    let text = redact_credentials(text, &[]);
    block.insert("text".into(), json!(text));
    block.insert("editedAt".into(), json!(now));
    let shown = match block.get("title").and_then(Value::as_str) {
        Some(title) if !title.is_empty() => format!("{title}\n\n{text}"),
        _ => text,
    };
    row["text"] = json!(shown);
    Some(row)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

async fn save(State(writes): State<ConversationWrites>, request: Request) -> Response {
    if request.extensions().get::<CompanionRead>().is_none() {
        match phone(&writes.app.desktop, request.headers(), Needs::Client) {
            Err(refusal) => return *refusal,
            Ok(Some(_)) => return refuse(StatusCode::NOT_IMPLEMENTED, SESSION_GAP),
            Ok(None) => {
                if let Err(refusal) = writes
                    .app
                    .desktop
                    .authorize_fixture_mutation(request.headers())
                {
                    return crate::protocol::refusal_response(refusal);
                }
            }
        }
    }
    if *request.method() != Method::POST {
        return refuse(StatusCode::METHOD_NOT_ALLOWED, "Use POST.");
    }
    let asked = match read_limited(request.into_body(), BODY_MAX).await {
        Ok(bytes) => Save::parse(&bytes),
        Err(_) => None,
    };
    let Some(asked) = asked else {
        return refuse(StatusCode::BAD_REQUEST, WANTED);
    };
    let Some(slot) = writes.slot() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        writes
            .with_lease(Gate::Write, |lease| persist(&writes, lease, &asked))
            .unwrap_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())
    })
    .await
    .unwrap_or_else(|_| failed())
}

fn failed() -> Response {
    refuse(
        StatusCode::INTERNAL_SERVER_ERROR,
        "couldn't save that draft",
    )
}

/// Whether this conversation is a bot's own: a room shows the block view-only.
fn own_conversation(writes: &ConversationWrites, thread: &str) -> bool {
    let state = writes.app.workspace.state.lock().expect("workspace lock");
    let holds = |owner: &Value| {
        owner["threadId"] == thread
            || owner["tasks"]
                .as_array()
                .is_some_and(|tasks| tasks.iter().any(|task| task["threadId"] == thread))
    };
    let any = |owners: &str| {
        state
            .snapshot
            .get(owners)
            .and_then(Value::as_array)
            .is_some_and(|owners| owners.iter().any(holds))
    };
    any("bots") && !any("groups")
}

fn persist(writes: &ConversationWrites, lease: &WorkspaceLease, asked: &Save) -> Response {
    if !own_conversation(writes, &asked.thread) {
        return not_here();
    }
    match writes
        .history
        .contains_message(&asked.thread, &asked.message)
    {
        Ok(true) => {}
        Ok(false) => return not_here(),
        Err(cause) => {
            eprintln!("draft could not read the conversation: {cause}");
            return failed();
        }
    }
    let saved = writes.writable.messages().write(lease, |tx| {
        let Some(row) = stored_row(tx, &asked.thread, &asked.message)?
            .and_then(|row| with_text(&row, &asked.text, now()))
        else {
            return Ok(None);
        };
        tx.execute(
            "UPDATE messages SET text = ?3, json = ?4, search_text = ?5 WHERE thread_id = ?1 AND id = ?2",
            params![
                asked.thread,
                asked.message,
                row["text"].as_str(),
                row.to_string(),
                row["text"].as_str().and_then(search_text)
            ],
        )
        .map_err(io::Error::other)?;
        Ok(Some(row))
    });
    match saved {
        Ok(Some(row)) => {
            publish(writes, &asked.thread, &row);
            (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
        }
        Ok(None) => not_here(),
        Err(cause) => {
            eprintln!("draft could not be saved: {cause}");
            failed()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(body: Value) -> Option<Save> {
        Save::parse(body.to_string().as_bytes())
    }

    #[test]
    fn only_the_three_fields_are_taken() {
        assert!(parse(json!({ "threadId": "t", "messageId": "m", "text": " a " })).is_some());
        for bad in [
            json!({ "threadId": "t", "messageId": "m" }),
            json!({ "threadId": "t", "messageId": "m", "text": " \n" }),
            json!({ "threadId": "", "messageId": "m", "text": "a" }),
            json!({ "threadId": "t", "messageId": "m", "text": "a", "botId": "b" }),
            json!({ "threadId": "t", "messageId": "m", "text": "a".repeat(TEXT_MAX + 1) }),
            json!([]),
        ] {
            assert_eq!(parse(bad), None);
        }
    }

    #[test]
    fn the_block_and_the_message_text_change_together() {
        let row = json!({ "id": "m", "text": "Post\n\nold", "draftBlock": { "botId": "b", "title": "Post", "text": "old" } });
        let saved = with_text(&row, "new", 7).unwrap();
        assert_eq!(saved["text"], "Post\n\nnew");
        assert_eq!(
            saved["draftBlock"],
            json!({ "botId": "b", "title": "Post", "text": "new", "editedAt": 7 })
        );
        let untitled =
            json!({ "id": "m", "text": "old", "draftBlock": { "botId": "b", "text": "old" } });
        assert_eq!(with_text(&untitled, "new", 7).unwrap()["text"], "new");
        assert!(with_text(&json!({ "id": "m", "text": "old" }), "new", 7).is_none());
    }

    #[test]
    fn a_pasted_key_is_masked_before_it_is_stored() {
        let row = json!({ "id": "m", "draftBlock": { "botId": "b", "text": "old" } });
        let key = format!("sk-ant-api03-{}", "a1B2".repeat(20));
        let saved = with_text(&row, &format!("use {key}"), 7).unwrap();
        assert!(!saved.to_string().contains(&key));
    }
}
