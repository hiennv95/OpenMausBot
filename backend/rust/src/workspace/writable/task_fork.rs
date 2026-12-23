use super::{ConversationWrites, settings};
use crate::workspace::DEFAULT_PAGE;
use crate::workspace::history::Anchor;
use crate::workspace::phone_history::{mutation_peer, no_route, read_limited};
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use omb_backend::registry::{Part, prepend_forked_task, read_leased_part};
use omb_backend::workspace_lease::WorkspaceLease;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::io;
use std::sync::LazyLock;

const BODY_LIMIT: usize = 1_000_000;

pub(in crate::workspace) fn router(writes: ConversationWrites) -> Router {
    Router::new()
        .route("/api/bots/{id}/tasks/{thread}/forks", post(fork))
        .with_state(writes)
}

fn refuse(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn refuse_with_key(status: StatusCode, message: &str, key: &str) -> Response {
    (status, Json(json!({ "error": message, "errorKey": key }))).into_response()
}

fn busy() -> Response {
    refuse_with_key(
        StatusCode::CONFLICT,
        "Wait for this conversation to finish before forking it.",
        "serverError.forkBusy",
    )
}

fn no_text() -> Response {
    refuse_with_key(
        StatusCode::NOT_FOUND,
        "This conversation has no text message to fork from yet.",
        "serverError.forkNoText",
    )
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

/// Node's `titleFromMessage` (server/thread-title.ts).
fn title_from_message(text: &str) -> String {
    static NOTE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\[From [^\]\n]* · [^\]\n]* · (?:their own request|on their behalf at your level|information only)(?: — [^\]\n]*)?\]")
            .expect("note pattern")
    });
    static WRAPPER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)^\s*</?pasted-text(?:\s+index="\d+")?\s*>\s*$"#).expect("wrapper pattern")
    });
    let trimmed = js_trim(text);
    let stripped = js_trim(NOTE.replace(trimmed, "").as_ref()).to_owned();
    let lines: Vec<&str> = stripped.split('\n').collect();
    let opens_with_paste =
        WRAPPER.is_match(lines[0]) && text.to_ascii_lowercase().contains("</pasted-text>");
    let line = if opens_with_paste {
        let mut inside = false;
        let mut found = "";
        for raw in &lines {
            let line = js_trim(raw);
            if WRAPPER.is_match(line) {
                inside = !line.starts_with("</");
            } else if inside && !line.is_empty() {
                found = line;
                break;
            }
        }
        found
    } else {
        js_trim(lines[0])
    };
    let units: Vec<u16> = line.encode_utf16().collect();
    if units.len() > 48 {
        let mut prefix = &units[..47];
        if prefix
            .last()
            .is_some_and(|unit| (0xd800..=0xdbff).contains(unit))
        {
            prefix = &prefix[..prefix.len() - 1];
        }
        return format!("{}…", String::from_utf16_lossy(prefix));
    }
    if line.is_empty() {
        "New task".to_owned()
    } else {
        line.to_owned()
    }
}

enum Request2 {
    Message(String),
    Latest { leaf: Option<String> },
    Side,
}

/// Node's `parseForkRequest(body, true)` (server/routes/fork-request.ts).
fn parse(body: &Value) -> Option<Request2> {
    let object = body.as_object()?;
    let only = |key: &str| object.len() == 1 && object.contains_key(key);
    if only("messageId")
        && let Some(id) = object["messageId"].as_str()
    {
        return Some(Request2::Message(id.to_owned()));
    }
    if only("side") && is_side_id(&object["side"]) {
        return Some(Request2::Side);
    }
    if object.get("latest") != Some(&Value::Bool(true)) {
        return None;
    }
    if object.len() == 1 {
        return Some(Request2::Latest { leaf: None });
    }
    if object.len() == 2
        && let Some(leaf) = object
            .get("branchLeafId")
            .and_then(Value::as_str)
            .filter(|leaf| !leaf.is_empty())
    {
        return Some(Request2::Latest {
            leaf: Some(leaf.to_owned()),
        });
    }
    None
}

fn is_side_id(value: &Value) -> bool {
    static SIDE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\w-]{1,80}$").expect("side id"));
    value.as_str().is_some_and(|id| SIDE.is_match(id))
}

async fn fork(
    State(writes): State<ConversationWrites>,
    Path((bot_id, thread)): Path<(String, String)>,
    request: Request,
) -> Response {
    let word = |value: &str| {
        !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    };
    if !word(&bot_id) || !word(&thread) {
        return no_route(&writes.app.desktop, &request);
    }
    if let Err(refusal) = mutation_peer(&writes.app.desktop, request.headers()) {
        return *refusal;
    }
    let known = {
        let state = writes.app.workspace.state.lock().expect("workspace lock");
        state.snapshot["bots"].as_array().is_some_and(|bots| {
            bots.iter().any(|bot| {
                bot["id"] == bot_id
                    && bot["tasks"]
                        .as_array()
                        .is_some_and(|tasks| tasks.iter().any(|task| task["threadId"] == thread))
            })
        })
    };
    if !known {
        return refuse(StatusCode::NOT_FOUND, "no such conversation");
    }
    let bytes = match read_limited(request.into_body(), BODY_LIMIT).await {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    let body: Value = if bytes.is_empty() {
        json!({})
    } else {
        match omb_backend::json_input::from_slice(&bytes) {
            Ok(body) => body,
            Err(_) => return refuse(StatusCode::BAD_REQUEST, "invalid JSON body"),
        }
    };
    let Some(fork) = parse(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "Provide a string messageId or set latest to true",
        );
    };
    let (anchor, leaf) = match fork {
        Request2::Side => {
            return refuse(
                StatusCode::NOT_IMPLEMENTED,
                "side conversations are not forked by this backend",
            );
        }
        Request2::Message(id) => (Some(id), None),
        Request2::Latest { leaf } => (None, leaf),
    };
    let Some(slot) = writes.slot() else {
        return refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "workspace write in progress",
        );
    };
    let mut lease = writes.writable.lease.clone().lock_owned().await;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        persist(&writes, &mut lease, &bot_id, &thread, anchor, leaf)
    })
    .await
    .unwrap_or_else(|_| {
        refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            "couldn't fork that thread",
        )
    })
}

fn failed() -> Response {
    refuse(
        StatusCode::INTERNAL_SERVER_ERROR,
        "couldn't fork that thread",
    )
}

fn branch(rows: Vec<Value>, leaf: Option<String>) -> Vec<Value> {
    let mut by_id: HashMap<String, Value> = rows
        .into_iter()
        .filter_map(|row| Some((row["id"].as_str()?.to_owned(), row)))
        .collect();
    let mut path = Vec::new();
    let mut current = leaf;
    while let Some(row) = current.and_then(|id| by_id.remove(&id)) {
        current = row["parentId"].as_str().map(str::to_owned);
        path.push(row);
    }
    path.reverse();
    path
}

fn persist(
    writes: &ConversationWrites,
    lease: &mut WorkspaceLease,
    bot_id: &str,
    thread: &str,
    anchor: Option<String>,
    leaf: Option<String>,
) -> Response {
    let workspace = &writes.app.workspace;
    let (projected, wire_source) = {
        let state = workspace.state.lock().expect("workspace lock");
        let Some(bot) = state.snapshot["bots"]
            .as_array()
            .and_then(|bots| bots.iter().find(|bot| bot["id"] == bot_id))
        else {
            return refuse(StatusCode::NOT_FOUND, "no such conversation");
        };
        let Some(task) = bot["tasks"]
            .as_array()
            .and_then(|tasks| tasks.iter().find(|task| task["threadId"] == thread))
        else {
            return refuse(StatusCode::NOT_FOUND, "no such conversation");
        };
        (bot.clone(), task.clone())
    };
    if wire_source["busy"] == true {
        return busy();
    }
    let Ok(roster) = read_leased_part(lease, Part::Bots) else {
        return failed();
    };
    let Some(stored_bot) = roster
        .as_array()
        .and_then(|bots| bots.iter().find(|bot| bot["id"] == bot_id))
    else {
        return refuse(StatusCode::NOT_FOUND, "no such conversation");
    };
    let Some(source) = stored_bot["tasks"]
        .as_array()
        .and_then(|tasks| tasks.iter().find(|task| task["threadId"] == thread))
    else {
        return refuse(StatusCode::NOT_FOUND, "no such conversation");
    };
    let page = match writes.history.fork_source(thread) {
        Ok(page) => page,
        Err(error) if error.kind() == io::ErrorKind::FileTooLarge => {
            return refuse(
                StatusCode::NOT_IMPLEMENTED,
                "this conversation is too long to fork here",
            );
        }
        Err(error) if error.kind() == io::ErrorKind::Unsupported => {
            return StatusCode::NOT_IMPLEMENTED.into_response();
        }
        Err(_) => return failed(),
    };
    let from = leaf.or(page.active_leaf_id.clone());
    let path = branch(page.messages, from);
    let found = path.iter().rposition(|row| {
        row["kind"] == "text"
            && (row["role"] == "user" || row["role"] == "bot")
            && anchor.as_deref().is_none_or(|id| row["id"] == id)
    });
    let Some(at) = found else {
        return if anchor.is_none() {
            no_text()
        } else {
            refuse(
                StatusCode::NOT_FOUND,
                "no such completed message in this conversation",
            )
        };
    };
    let history: Vec<Value> = path[..=at].to_vec();
    let message_id = history[at]["id"].as_str().expect("message id").to_owned();
    let title = title_from_message(history[at]["text"].as_str().unwrap_or_default());
    let now = match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(elapsed) => elapsed.as_millis() as u64,
        Err(_) => return failed(),
    };
    let new_thread = uuid::Uuid::new_v4().to_string();
    let mut record = Map::new();
    record.insert("threadId".into(), json!(new_thread));
    record.insert("title".into(), json!(title));
    record.insert("createdAt".into(), json!(now));
    record.insert("updatedAt".into(), json!(now));
    for key in ["cwd"] {
        if let Some(value) = source.get(key) {
            record.insert(key.into(), value.clone());
        }
    }
    if let Some(project) = source["projectId"].as_str().filter(|id| !id.is_empty()) {
        record.insert("projectId".into(), json!(project));
    }
    record.insert("resumeCursors".into(), json!({}));
    if let Some(pick) = source.get("modelSelection").filter(|pick| !pick.is_null()) {
        let same = |key: &str| pick.get(key) == stored_bot["modelSelection"].get(key);
        if !["instanceId", "model", "effort", "variant"]
            .iter()
            .all(|key| same(key))
        {
            record.insert("modelSelection".into(), pick.clone());
        }
    }
    let mode = wire_source["approvalMode"]
        .as_str()
        .or(projected["approvalMode"].as_str())
        .unwrap_or("ask")
        .to_owned();
    record.insert("autoApprove".into(), json!(mode == "auto"));
    record.insert("approvalMode".into(), json!(mode));
    let always = wire_source
        .get("alwaysAllow")
        .or(projected.get("alwaysAllow"))
        .filter(|list| list.is_array())
        .cloned()
        .unwrap_or_else(|| json!([]));
    record.insert("alwaysAllow".into(), always);
    record.insert("unread".into(), json!(false));
    for key in ["outside", "botApi"] {
        if let Some(value) = source.get(key).filter(|value| !value.is_null()) {
            record.insert(key.into(), value.clone());
        }
    }
    for key in ["botApiPlatform", "botApiAsOwner"] {
        if source.get(key).is_some_and(|value| value == &json!(true)) {
            record.insert(key.into(), json!(true));
        }
    }
    if let Some(surface) = source.get("surface").filter(|surface| {
        surface.as_str().is_some_and(|name| !name.is_empty()) && source["surfaceSource"] != "auto"
    }) {
        record.insert("surface".into(), surface.clone());
        if let Some(origin) = source["surfaceSource"]
            .as_str()
            .filter(|origin| !origin.is_empty())
        {
            record.insert("surfaceSource".into(), json!(origin));
        }
    }
    record.insert(
        "origin".into(),
        json!({ "threadId": thread, "messageId": message_id }),
    );
    record.insert("lastReadMessageId".into(), json!(message_id));
    let record = Value::Object(record);

    if writes
        .writable
        .messages()
        .import_fork(lease, &new_thread, &history, &message_id)
        .is_err()
    {
        let _ = writes.writable.messages().discard_fork(lease, &new_thread);
        return failed();
    }
    if let Err(error) = prepend_forked_task(lease, bot_id, &record) {
        eprintln!("fork failed: {error}");
        if let Err(undo) = writes.writable.messages().discard_fork(lease, &new_thread) {
            eprintln!("fork rollback failed: {undo}");
        }
        return failed();
    }

    let mut wire = record.clone();
    let wire_fields = wire.as_object_mut().expect("task record");
    wire_fields.shift_remove("resumeCursors");
    wire_fields.insert("activity".into(), json!("idle"));
    wire_fields.insert("busy".into(), json!(false));
    wire_fields.insert(
        "modelSelection".into(),
        record
            .get("modelSelection")
            .cloned()
            .unwrap_or_else(|| projected["modelSelection"].clone()),
    );
    wire_fields.insert(
        "followsBotModel".into(),
        json!(record.get("modelSelection").is_none()),
    );
    wire_fields.insert("waitingForTeammates".into(), json!(false));
    let mut projected = projected;
    projected["tasks"]
        .as_array_mut()
        .expect("validated task array")
        .insert(0, wire.clone());
    let mut state = workspace.state.lock().expect("workspace lock");
    if let Some(mut stored) = writes.writable.stored() {
        let mut stored_record = record;
        stored_record["activity"] = json!("idle");
        stored_record["busy"] = json!(false);
        stored.prepend_task(bot_id, stored_record);
    }
    let bots = state.snapshot["bots"]
        .as_array_mut()
        .expect("validated bots");
    let bot = bots
        .iter_mut()
        .find(|bot| bot["id"] == bot_id)
        .expect("bot ID is stable under the writer lease");
    *bot = projected.clone();
    writes.register_bot(
        &projected,
        state.snapshot["bots"].as_array().expect("bots"),
        state.snapshot["groups"].as_array().expect("groups"),
    );
    workspace.publish(&mut state, settings(&projected));
    drop(state);
    let mut shown = projected;
    if let Some(current) = shown["threadId"].as_str()
        && let Ok(Some(page)) = writes.history.page(current, DEFAULT_PAGE, Anchor::Latest)
    {
        shown["messages"] = Value::Array(page.messages);
        shown["hasMore"] = json!(page.has_more);
        shown["activeLeafId"] = json!(page.active_leaf_id);
    }
    (
        StatusCode::CREATED,
        Json(json!({ "bot": shown, "task": wire })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::title_from_message;

    #[test]
    fn titles_follow_the_first_line_of_the_message() {
        assert_eq!(
            title_from_message("  Plan the move\nsecond line"),
            "Plan the move"
        );
        assert_eq!(title_from_message("  \n "), "New task");
        let long = "a".repeat(60);
        assert_eq!(title_from_message(&long), format!("{}…", "a".repeat(47)));
        assert_eq!(title_from_message(&"a".repeat(48)), "a".repeat(48));
        let astral = format!("{}😀tail text that goes on", "b".repeat(46));
        assert_eq!(title_from_message(&astral), format!("{}…", "b".repeat(46)));
    }

    #[test]
    fn a_delivery_note_and_a_paste_wrapper_do_not_name_the_thread() {
        let note = "[From Ana · message · their own request]\nOrder pizza";
        assert_eq!(title_from_message(note), "Order pizza");
        let paste = "<pasted-text index=\"1\">\n\nfirst pasted line\nmore\n</pasted-text>\nask";
        assert_eq!(title_from_message(paste), "first pasted line");
        assert_eq!(
            title_from_message("<pasted-text>\nno close"),
            "<pasted-text>"
        );
    }
}
