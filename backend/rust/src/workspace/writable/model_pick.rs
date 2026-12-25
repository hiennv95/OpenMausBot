use super::{ConversationWrites, error, publish_task_change, settings};
use crate::desktop::FixturePeer;
use crate::workspace::bot_profile::arrive::{self, EFFORT_LEVELS};
use crate::workspace::{DEFAULT_PAGE, history};
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use omb_backend::registry::pick_bot_thread_model;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};

/// Node's `PATCH /api/bots/{id}/tasks/{thread}` with a model selection, for a conversation at the
/// Ask level. A change that would also touch permissions, the bot's default model or another
/// thread setting is not made here.
pub(super) fn pick(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    id: &str,
    thread: &str,
    body: &Map<String, Value>,
    peer: FixturePeer,
) -> Response {
    if matches!(peer, FixturePeer::Companion)
        || body
            .keys()
            .any(|key| !matches!(key.as_str(), "modelSelection" | "requireAvailableModel"))
    {
        return unavailable();
    }
    let require = match body.get("requireAvailableModel") {
        None => false,
        Some(Value::Bool(require)) => *require,
        Some(_) => {
            return error(
                StatusCode::BAD_REQUEST,
                "requireAvailableModel must be a boolean",
            );
        }
    };
    let workspace = &writes.app.workspace;
    let mut state = workspace.state.lock().expect("workspace lock");
    let Some(bot) = state.snapshot["bots"]
        .as_array_mut()
        .expect("projected bots")
        .iter_mut()
        .find(|bot| bot["id"] == id)
    else {
        return error(StatusCode::NOT_FOUND, "no such task");
    };
    let Some(task) = bot["tasks"]
        .as_array()
        .expect("projected tasks")
        .iter()
        .find(|task| task["threadId"] == thread)
    else {
        return error(StatusCode::NOT_FOUND, "no such task");
    };
    let asks = |owner: &Value| {
        matches!(owner["approvalMode"].as_str(), None | Some("ask")) && owner["autoApprove"] != true
    };
    if bot["approvalMode"] != "ask" || !asks(bot) || !asks(task) {
        return unavailable();
    }
    let busy = task["busy"] == true;
    let current = task["modelSelection"].clone();
    let selection = match checked(lease, require, &body["modelSelection"]) {
        Ok(selection) => selection,
        Err(refusal) => return *refusal,
    };
    let differs = |a: &Value, b: &Value, keys: &[&str]| keys.iter().any(|key| a[*key] != b[*key]);
    if busy && differs(&selection, &current, &["instanceId", "model"]) {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "the bot is working — stop it before changing models",
                "errorKey": "serverError.model.botBusy",
            })),
        )
            .into_response();
    }
    let follows = !differs(
        &selection,
        &bot["modelSelection"],
        &["instanceId", "model", "effort", "variant"],
    );
    let own = (!follows).then_some(&selection);
    let active = bot["threadId"]
        .as_str()
        .expect("selected thread")
        .to_owned();
    let Ok(Some(page)) = writes
        .history
        .page(&active, DEFAULT_PAGE, history::Anchor::Latest)
    else {
        return failed();
    };
    let Some(mut stored) = writes.writable.stored() else {
        return unavailable();
    };
    let mut granting = false;
    let next = stored.reproject_bot(id, |record| {
        granting = record.get("approvalGrant").is_some();
        if granting {
            return Ok(false);
        }
        match own {
            Some(own) => record.insert("newThreadModel".into(), own.clone()),
            None => record.shift_remove("newThreadModel"),
        };
        let task = record["tasks"]
            .as_array_mut()
            .into_iter()
            .flatten()
            .find(|task| task["threadId"] == thread)
            .and_then(Value::as_object_mut)
            .ok_or_else(|| std::io::Error::other("no such task"))?;
        match own {
            Some(own) => task.insert("modelSelection".into(), own.clone()),
            None => task.shift_remove("modelSelection"),
        };
        Ok(true)
    });
    if granting {
        return error(
            StatusCode::CONFLICT,
            "the bot's approval mode is still being confirmed",
        );
    }
    let saved = next.and_then(|next| {
        let next = next.expect("a changed bot");
        pick_bot_thread_model(lease, id, thread, own, next.kept())?;
        let result = next.task(thread);
        stored.commit(next, true, bot);
        Ok(result)
    });
    let result = match saved {
        Ok(result) => result,
        Err(cause) => {
            eprintln!("model change failed: {cause}");
            return failed();
        }
    };
    let mut response = settings(bot);
    response["messages"] = Value::Array(page.messages);
    response["activeLeafId"] = json!(page.active_leaf_id);
    response["hasMore"] = json!(page.has_more);
    let whole = settings(bot);
    publish_task_change(workspace, &mut state, &whole, thread);
    Json(json!({ "bot": response, "task": result })).into_response()
}

/// The words the route refuses with; `arrive::offered` then checks the instance, model and effort.
fn checked(lease: &WorkspaceLease, require: bool, raw: &Value) -> Result<Value, Box<Response>> {
    let bad = |message: String| {
        Box::new((StatusCode::BAD_REQUEST, Json(json!({ "error": message }))).into_response())
    };
    let Some(raw) = raw.as_object() else {
        return Err(bad("modelSelection must be an object".into()));
    };
    let mut named = Map::new();
    for key in ["instanceId", "model"] {
        let Some(text) = raw
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
        else {
            return Err(bad(format!("modelSelection.{key} is required")));
        };
        named.insert(key.into(), json!(text));
    }
    if let Some(effort) = raw.get("effort") {
        if !effort
            .as_str()
            .is_some_and(|level| EFFORT_LEVELS.contains(&level))
        {
            let shown = effort
                .as_str()
                .map_or_else(|| effort.to_string(), str::to_owned);
            return Err(bad(format!("effort \"{shown}\" is not recognized")));
        }
        named.insert("effort".into(), effort.clone());
    }
    if raw.contains_key("variant") {
        return Err(Box::new(unavailable()));
    }
    arrive::offered(lease, require, Some(Value::Object(named)), Value::Null)
}

fn unavailable() -> Response {
    error(
        StatusCode::NOT_IMPLEMENTED,
        "this model change is not available",
    )
}

fn failed() -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "couldn't change that conversation",
    )
}
