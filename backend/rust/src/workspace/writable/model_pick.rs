use super::{ConversationWrites, Gate, error, publish_task_change, settings};
use crate::desktop::FixturePeer;
use crate::workspace::bot_profile::arrive::{self, EFFORT_LEVELS};
use crate::workspace::{DEFAULT_PAGE, history, projection::StoredBots};
use axum::Json;
use axum::body::Bytes;
use axum::extract::{FromRequest, Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use omb_backend::registry::{pick_bot_thread_model, set_fields};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};

type Fields = Vec<(&'static str, Option<Value>)>;

fn asks(owner: &Value) -> bool {
    matches!(owner["approvalMode"].as_str(), None | Some("ask")) && owner["autoApprove"] != true
}

/// Node's `ASK_NOW`.
fn ask_now() -> Fields {
    vec![
        ("approvalMode", Some(json!("ask"))),
        ("autoApprove", Some(json!(false))),
        ("alwaysAllow", Some(json!([]))),
    ]
}

fn differs(a: &Value, b: &Value, keys: &[&str]) -> bool {
    keys.iter().any(|key| a[*key] != b[*key])
}

fn bot_busy_error() -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": "the bot is working — stop it before changing models",
            "errorKey": "serverError.model.botBusy",
        })),
    )
        .into_response()
}

/// Whether the bot works somewhere that is none of its threads: a room, whose turn this server cannot judge.
fn busy_elsewhere(bot: &Value) -> bool {
    bot["busy"] == true
        && !bot["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|task| task["busy"] == true)
}

/// Node's `PATCH /api/bots/{id}/tasks/{thread}` with a model selection. A thread stays at the level it is, which must be
/// Ask, unless `resetApprovalToAsk` lowers it; nothing here raises one. Another thread setting in the same body is not
/// served.
pub(super) fn pick(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    id: &str,
    thread: &str,
    body: &Map<String, Value>,
    peer: FixturePeer,
) -> Response {
    const FLAGS: [&str; 3] = [
        "requireAvailableModel",
        "updateBotDefault",
        "resetApprovalToAsk",
    ];
    if matches!(peer, FixturePeer::Companion)
        || body
            .keys()
            .any(|key| key != "modelSelection" && !FLAGS.contains(&key.as_str()))
    {
        return unavailable();
    }
    let mut flags = [false; 3];
    for (flag, key) in flags.iter_mut().zip(FLAGS) {
        match body.get(key) {
            None => {}
            Some(Value::Bool(value)) => *flag = *value,
            Some(_) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": format!("{key} must be a boolean")})),
                )
                    .into_response();
            }
        }
    }
    let [require, update_default, reset] = flags;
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
    if reset {
        if task["approvalMode"] == "custom" || (update_default && bot["approvalMode"] == "custom") {
            return error(
                StatusCode::FORBIDDEN,
                "Leaving Custom approval requires confirmation in the packaged desktop app",
            );
        }
    } else if bot["approvalMode"] != "ask"
        || !asks(bot)
        || !asks(task)
        || (update_default && !bot["tasks"].as_array().into_iter().flatten().all(asks))
    {
        return unavailable();
    }
    let busy = task["busy"] == true;
    let current = task["modelSelection"].clone();
    let selection = match checked(lease, require, &body["modelSelection"]) {
        Ok(selection) => selection,
        Err(refusal) => return *refusal,
    };
    if busy && differs(&selection, &current, &["instanceId", "model"]) {
        return bot_busy_error();
    }
    if update_default && busy_elsewhere(bot) {
        return unavailable();
    }
    if reset && busy {
        return error(
            StatusCode::CONFLICT,
            "Stop work in the selected scope before switching its permissions",
        );
    }
    let follows = update_default
        || !differs(
            &selection,
            &bot["modelSelection"],
            &["instanceId", "model", "effort", "variant"],
        );
    let own = (!follows).then(|| selection.clone());
    let mut of_task: Fields = vec![("modelSelection", own.clone())];
    let mut of_bot: Fields = if update_default {
        vec![
            ("modelSelection", Some(selection)),
            ("newThreadModel", None),
        ]
    } else {
        vec![("newThreadModel", own)]
    };
    if reset {
        of_task.extend(ask_now());
        if update_default {
            of_bot.extend(ask_now());
        }
    }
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
    let result = match save(
        &mut stored,
        lease,
        bot,
        thread,
        (&of_task, &of_bot),
        update_default,
    ) {
        Ok(result) => result,
        Err(refusal) => return *refusal,
    };
    let mut response = settings(bot);
    response["messages"] = Value::Array(page.messages);
    response["activeLeafId"] = json!(page.active_leaf_id);
    response["hasMore"] = json!(page.has_more);
    let whole = settings(bot);
    publish_task_change(workspace, &mut state, &whole, thread);
    Json(json!({ "bot": response, "task": result })).into_response()
}

/// Writes a switch to the stored bot and the one shown; the changed thread as it now reads.
fn save(
    stored: &mut StoredBots,
    lease: &WorkspaceLease,
    bot: &mut Value,
    thread: &str,
    (of_task, of_bot): (&Fields, &Fields),
    every_thread: bool,
) -> Result<Value, Box<Response>> {
    let id = bot["id"].as_str().expect("bot id").to_owned();
    let mut refusal = None;
    let next = stored.reproject_bot(&id, |record| {
        if record.get("approvalGrant").is_some() {
            refusal = Some(error(
                StatusCode::CONFLICT,
                "the bot's approval mode is still being confirmed",
            ));
            return Ok(false);
        }
        // Node's new default also writes each thread's own level. Only one thread is written here, so every thread must
        // already hold its own: otherwise a later change to the bot's would reach one Node had fixed.
        if every_thread
            && !record["tasks"]
                .as_array()
                .into_iter()
                .flatten()
                .all(|task| {
                    task["approvalMode"]
                        .as_str()
                        .is_some_and(|mode| mode != "custom")
                        && task["autoApprove"].is_boolean()
                        && task["alwaysAllow"].is_array()
                })
        {
            refusal = Some(unavailable());
            return Ok(false);
        }
        set_fields(record, of_bot);
        let task = record["tasks"]
            .as_array_mut()
            .into_iter()
            .flatten()
            .find(|task| task["threadId"] == thread)
            .and_then(Value::as_object_mut)
            .ok_or_else(|| std::io::Error::other("no such task"))?;
        set_fields(task, of_task);
        Ok(true)
    });
    if let Some(refusal) = refusal {
        return Err(Box::new(refusal));
    }
    next.and_then(|next| {
        let next = next.expect("a changed bot");
        pick_bot_thread_model(lease, &id, thread, (of_task, of_bot), next.kept())?;
        let result = next.task(thread);
        stored.commit(next, true, bot);
        Ok(result)
    })
    .map_err(|cause| {
        eprintln!("model change failed: {cause}");
        Box::new(failed())
    })
}

/// `PATCH /api/bots/{id}/model`: the bot's default, and its selected thread follows it again.
pub(super) async fn switch(
    State(writes): State<ConversationWrites>,
    Path(bot): Path<String>,
    request: Request,
) -> Response {
    let peer = match writes.peer(request.headers(), false) {
        Ok(peer) => peer,
        Err(refusal) => return crate::protocol::refusal_response(refusal),
    };
    let bytes = match Bytes::from_request(request, &()).await {
        Ok(bytes) => bytes,
        Err(refusal) => return refusal.into_response(),
    };
    let Ok(body) = omb_backend::json_input::from_slice::<Value>(&bytes) else {
        return error(StatusCode::BAD_REQUEST, "body must be a JSON object");
    };
    if matches!(peer, FixturePeer::Companion) {
        return unavailable();
    }
    if let Some(key) = body.as_object().and_then(|body| {
        body.keys()
            .find(|key| !["instanceId", "model", "effort", "variant"].contains(&key.as_str()))
    }) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": format!("unsupported model field: {key}")})),
        )
            .into_response();
    }
    let Some(slot) = writes.slot() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        writes
            .with_lease(Gate::Write, |lease| {
                set_default(&writes, lease, &bot, &body)
            })
            .unwrap_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())
    })
    .await
    .unwrap_or_else(|_| failed())
}

fn set_default(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    id: &str,
    body: &Value,
) -> Response {
    let workspace = &writes.app.workspace;
    let mut state = workspace.state.lock().expect("workspace lock");
    let Some(bot) = state.snapshot["bots"]
        .as_array_mut()
        .expect("projected bots")
        .iter_mut()
        .find(|bot| bot["id"] == id)
    else {
        return error(StatusCode::NOT_FOUND, "no such bot");
    };
    let thread = bot["threadId"]
        .as_str()
        .expect("selected thread")
        .to_owned();
    let Some(tasks) = bot["tasks"].as_array() else {
        return failed();
    };
    let Some(task) = tasks
        .iter()
        .find(|task| task["threadId"] == thread.as_str())
    else {
        return failed();
    };
    let selection = match checked(lease, true, body) {
        Ok(selection) => selection,
        Err(refusal) => return *refusal,
    };
    if task["busy"] == true
        && differs(
            &selection,
            &task["modelSelection"],
            &["instanceId", "model"],
        )
    {
        return bot_busy_error();
    }
    // A Custom thread that followed the bot would drop to Ask on another engine, which is not written here.
    if bot["approvalMode"] != "ask"
        || !asks(bot)
        || !asks(task)
        || tasks.iter().any(|task| task["approvalMode"] == "custom")
        || busy_elsewhere(bot)
    {
        return unavailable();
    }
    let Some(mut stored) = writes.writable.stored() else {
        return unavailable();
    };
    let of_task: Fields = vec![("modelSelection", None)];
    let of_bot: Fields = vec![
        ("modelSelection", Some(selection)),
        ("newThreadModel", None),
    ];
    if let Err(refusal) = save(&mut stored, lease, bot, &thread, (&of_task, &of_bot), false) {
        return *refusal;
    }
    let shown = settings(bot);
    workspace.publish(&mut state, shown.clone());
    Json(json!({ "bot": shown })).into_response()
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
    if let Some(variant) = raw.get("variant") {
        if !variant.as_str().is_some_and(|id| {
            (1..=256).contains(&id.encode_utf16().count())
                && id.trim() == id
                && !id.chars().any(char::is_control)
        }) {
            return Err(bad(
                "variant must be a non-empty model variant ID".to_owned()
            ));
        }
        if named.contains_key("effort") {
            return Err(bad(
                "choose either a model variant or an effort level".to_owned()
            ));
        }
        named.insert("variant".into(), variant.clone());
    }
    let selection = arrive::offered(lease, require, Some(Value::Object(named)), Value::Null)?;
    // Claude and Codex offer no variants; an engine that does has no turn here.
    if selection.get("variant").is_some() {
        return Err(Box::new(unavailable()));
    }
    Ok(selection)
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
