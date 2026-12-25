use super::ConversationWrites;
use crate::workspace::CompanionRead;
use crate::workspace::phone_history::{mutation_peer, no_route};
use axum::Json;
use axum::extract::{Extension, Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

const NO_MODEL: &str = "This server can't generate a title yet — rename the thread instead.";

fn word(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn has_task(bots: &Value, bot_id: &str, thread: &str) -> bool {
    bots.as_array().is_some_and(|bots| {
        bots.iter().any(|bot| {
            bot["id"] == bot_id
                && bot["tasks"]
                    .as_array()
                    .is_some_and(|tasks| tasks.iter().any(|task| task["threadId"] == thread))
        })
    })
}

/// `POST /api/bots/:id/tasks/:thread/title` up to the model's one-shot, which this server cannot run: nothing is written.
pub(super) async fn regenerate(
    State(writes): State<ConversationWrites>,
    Path((bot_id, thread)): Path<(String, String)>,
    companion: Option<Extension<CompanionRead>>,
    request: Request,
) -> Response {
    if !word(&bot_id) || !word(&thread) {
        return no_route(&writes.app.desktop, &request);
    }
    if companion.is_none()
        && let Err(refusal) = mutation_peer(&writes.app.desktop, request.headers())
    {
        return *refusal;
    }
    let known = {
        let state = writes.app.workspace.state.lock().expect("workspace lock");
        has_task(&state.snapshot["bots"], &bot_id, &thread)
    };
    if !known {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "no such task" })),
        )
            .into_response();
    }
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({ "error": NO_MODEL })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_task_of_that_bot_is_found() {
        let bots = json!([
            { "id": "a", "tasks": [{ "threadId": "t1" }] },
            { "id": "b", "tasks": [{ "threadId": "t2" }] },
            { "id": "c" },
        ]);
        assert!(has_task(&bots, "a", "t1"));
        assert!(!has_task(&bots, "a", "t2"));
        assert!(!has_task(&bots, "b", "t1"));
        assert!(!has_task(&bots, "c", "t1"));
        assert!(!has_task(&json!(null), "a", "t1"));
    }

    #[test]
    fn ids_are_words_as_the_pinned_route_matches_them() {
        assert!(word("bot_1-a"));
        assert!(!word(""));
        assert!(!word("a.b"));
        assert!(!word("a%2Fb"));
    }
}
