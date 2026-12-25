use super::{ConversationWrites, error, settings};
use crate::workspace::provider_settings::{Reach, reach};
use crate::workspace::turn_text::parse_send_id;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRequest, Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use omb_backend::registry::{
    DesktopSendId, TaskApproval, TaskOptions, TaskSave, create_desktop_task_with,
};
use omb_backend::workspace_lease::WorkspaceLease;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io;
use std::path::{Component, Path as FsPath, PathBuf};

pub(in crate::workspace) const BODY_LIMIT: usize = 1_000_000;

pub(in crate::workspace) fn router(writes: ConversationWrites) -> Router {
    Router::new()
        .route(
            "/api/bots/{id}/tasks",
            post(create).layer(DefaultBodyLimit::max(BODY_LIMIT)),
        )
        .with_state(writes)
}

fn refuse(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

enum Start {
    Own,
    /// The pick, and whether the bot's level cannot cross to its engine (`modelSwitchNeedsAsk`).
    Pick(Value, bool),
    Unsupported,
}

/// `startsOn` in `host/own-threads.ts` with `threadModelFallback` from `thread-model.ts`.
async fn start_model(lease: &WorkspaceLease, bot: &Value) -> io::Result<Start> {
    let Some(pick) = bot.get("newThreadModel").filter(|pick| !pick.is_null()) else {
        return Ok(Start::Own);
    };
    if pick == &bot["modelSelection"] {
        return Ok(Start::Own);
    }
    let (Some(instance), Some(model)) = (pick["instanceId"].as_str(), pick["model"].as_str())
    else {
        return Ok(Start::Own);
    };
    let Some(own) = bot["modelSelection"]["instanceId"].as_str() else {
        return Ok(Start::Unsupported);
    };
    let (mine, mine_driver) = reach(lease, instance).await?;
    let (theirs, their_driver) = reach(lease, own).await?;
    if mine == Reach::Unknown || theirs == Reach::Unknown {
        return Ok(Start::Unsupported);
    }
    if mine != Reach::Ready && theirs == Reach::Ready {
        return Ok(Start::Own);
    }
    let blank = |text: &str| text.trim_matches(js_space).is_empty();
    if blank(instance) || blank(model) {
        return Ok(Start::Own);
    }
    let plain = pick.as_object().is_some_and(|fields| {
        fields
            .keys()
            .all(|key| matches!(key.as_str(), "instanceId" | "model"))
    });
    if plain && mine_driver.is_some() && mine_driver == their_driver {
        Ok(Start::Pick(pick.clone(), bot["approvalMode"] == "custom"))
    } else {
        Ok(Start::Unsupported)
    }
}

fn js_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

/// `validateBotCwd` in `bot-cwd.ts`: the folder as `path.resolve` writes it, or why it is refused.
pub(in crate::workspace) fn checked_cwd(input: &Value) -> Result<Option<String>, String> {
    let Some(text) = input.as_str() else {
        return if input.is_null() {
            Ok(None)
        } else {
            Err("working folder must be a path".into())
        };
    };
    let trimmed = text.trim_matches(js_space);
    if trimmed.is_empty() {
        return Ok(None);
    }
    let expanded = if trimmed == "~" || trimmed.starts_with("~/") {
        let home = std::env::var("HOME").unwrap_or_default();
        format!("{home}{}", &trimmed[1..])
    } else {
        trimmed.to_owned()
    };
    if !FsPath::new(&expanded).is_absolute() {
        return Err("working folder must be an absolute path".into());
    }
    let mut resolved = PathBuf::new();
    for part in FsPath::new(&expanded).components() {
        match part {
            Component::ParentDir => {
                resolved.pop();
            }
            Component::CurDir => {}
            part => resolved.push(part),
        }
    }
    let shown = resolved.to_string_lossy().into_owned();
    match std::fs::metadata(&resolved) {
        Err(_) => Err(format!("that folder doesn't exist: {shown}")),
        Ok(stat) if !stat.is_dir() => Err(format!("that path is not a folder: {shown}")),
        Ok(_) => Ok(Some(shown)),
    }
}

pub(in crate::workspace) async fn create(
    State(writes): State<ConversationWrites>,
    Path(bot_id): Path<String>,
    request: Request,
) -> Response {
    #[cfg(feature = "companion-direct")]
    let routed = request
        .extensions()
        .get::<omb_backend::companion::direct::origin::CompanionRoomTask>()
        .map(|task| task.device().to_owned());
    #[cfg(not(feature = "companion-direct"))]
    let routed: Option<String> = None;
    let device = match routed {
        Some(device) => Some(device),
        None => match writes
            .app
            .desktop
            .authorize_fixture_mutation(request.headers())
        {
            Ok(crate::desktop::FixturePeer::Local) => None,
            Ok(crate::desktop::FixturePeer::Companion) => Some(
                request.headers()["x-openmausbot-companion-device"]
                    .to_str()
                    .expect("verified companion device")
                    .to_owned(),
            ),
            Err(refusal) => return crate::protocol::refusal_response(refusal),
        },
    };
    let bytes = match Bytes::from_request(request, &()).await {
        Ok(bytes) => bytes,
        Err(_) => return refuse(StatusCode::PAYLOAD_TOO_LARGE, "body too large"),
    };
    let body: Value = if bytes.iter().all(u8::is_ascii_whitespace) {
        json!({})
    } else {
        match omb_backend::json_input::from_slice(&bytes) {
            Ok(body) => body,
            Err(_) => return refuse(StatusCode::BAD_REQUEST, "invalid JSON body"),
        }
    };
    let Some(body) = body.as_object() else {
        return refuse(StatusCode::BAD_REQUEST, "body must be a JSON object");
    };
    let prepare = body.get("prepare");
    if prepare.is_some()
        && (prepare != Some(&Value::Bool(true))
            || body.get("select") != Some(&Value::Bool(false))
            || body.contains_key("cwd")
            || body.contains_key("approvalMode"))
    {
        return refuse(
            StatusCode::BAD_REQUEST,
            "prepare takes select false and no cwd or approvalMode",
        );
    }
    if prepare.is_some() {
        return (StatusCode::OK, Json(json!({ "prepared": null }))).into_response();
    }
    let select = match body.get("select") {
        None => true,
        Some(Value::Bool(select)) => *select,
        Some(_) => return refuse(StatusCode::BAD_REQUEST, "select must be a boolean"),
    };
    if body
        .get("quiet")
        .is_some_and(|quiet| quiet != &Value::Bool(true))
    {
        return refuse(StatusCode::BAD_REQUEST, "quiet must be true when given");
    }
    if !writes
        .app
        .workspace
        .state
        .lock()
        .expect("workspace lock")
        .snapshot["bots"]
        .as_array()
        .is_some_and(|bots| bots.iter().any(|bot| bot["id"] == bot_id))
    {
        return refuse(StatusCode::NOT_FOUND, "no such bot");
    }
    let approval = match body.get("approvalMode") {
        None => None,
        Some(Value::String(mode)) if mode == "ask" => Some(TaskApproval::ask()),
        Some(Value::String(mode)) if mode == "full" => {
            return refuse(
                StatusCode::FORBIDDEN,
                "New Full tasks require the operator's dedicated shared-workspace policy",
            );
        }
        Some(_) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                "new task approvalMode must be ask or full",
            );
        }
    };
    let Ok(send_id) = parse_send_id(body.get("sendId").cloned()) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "sendId must be a client-generated id",
        );
    };
    let Some(slot) = writes.slot() else {
        return refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "workspace write in progress",
        );
    };
    let mut lease = writes.writable.lease.clone().lock_owned().await;
    let bot = writes
        .app
        .workspace
        .state
        .lock()
        .expect("workspace lock")
        .snapshot["bots"]
        .as_array()
        .and_then(|bots| bots.iter().find(|bot| bot["id"] == bot_id).cloned());
    let Some(bot) = bot else {
        return refuse(StatusCode::NOT_FOUND, "no such bot");
    };
    let (start, approval) = match start_model(&lease, &bot).await {
        Ok(Start::Own) => (None, approval),
        Ok(Start::Pick(pick, false)) => (Some(pick), approval),
        Ok(Start::Pick(pick, true)) => (Some(pick), Some(TaskApproval::ask())),
        Ok(Start::Unsupported) => {
            return refuse(
                StatusCode::CONFLICT,
                "A saved model pick for new tasks is unsupported",
            );
        }
        Err(_) => {
            return refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                "couldn't create that task",
            );
        }
    };
    let new_task = NewTask {
        title: body
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        select,
        approval,
        send_id,
        cwd: body.get("cwd").cloned(),
        project: body.get("projectId").cloned(),
        quiet: body.contains_key("quiet"),
        start,
        device,
        opened_by: None,
        thread_id: None,
    };
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        persist(&writes, &mut lease, &bot_id, new_task)
    })
    .await
    .unwrap_or_else(|_| {
        refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            "couldn't create that task",
        )
    })
}

pub(in crate::workspace) struct NewTask {
    pub(in crate::workspace) title: String,
    pub(in crate::workspace) select: bool,
    pub(in crate::workspace) approval: Option<TaskApproval>,
    pub(in crate::workspace) send_id: Option<DesktopSendId>,
    pub(in crate::workspace) cwd: Option<Value>,
    pub(in crate::workspace) project: Option<Value>,
    pub(in crate::workspace) quiet: bool,
    pub(in crate::workspace) start: Option<Value>,
    pub(in crate::workspace) device: Option<String>,
    pub(in crate::workspace) opened_by: Option<Value>,
    pub(in crate::workspace) thread_id: Option<String>,
}

pub(in crate::workspace) fn persist(
    writes: &ConversationWrites,
    lease: &mut WorkspaceLease,
    bot_id: &str,
    new: NewTask,
) -> Response {
    persist_run(writes, lease, bot_id, new, None)
}

/// `persist` for the thread an automation's run works in.
pub(in crate::workspace) fn persist_run(
    writes: &ConversationWrites,
    lease: &mut WorkspaceLease,
    bot_id: &str,
    new: NewTask,
    routine_run_id: Option<String>,
) -> Response {
    let workspace = &writes.app.workspace;
    let mut projected = {
        let state = workspace.state.lock().expect("workspace lock");
        let Some(bot) = state.snapshot["bots"]
            .as_array()
            .and_then(|bots| bots.iter().find(|bot| bot["id"] == bot_id))
        else {
            return error(StatusCode::NOT_FOUND, "no such bot");
        };
        bot.clone()
    };
    let NewTask {
        title,
        select,
        approval,
        send_id,
        cwd,
        project,
        quiet,
        start,
        device,
        opened_by,
        thread_id,
    } = new;
    let main = projected["mainThreadId"]
        .as_str()
        .expect("projected main thread")
        .to_owned();
    let approval = match approval {
        Some(approval) => approval,
        None => match TaskApproval::deserialize(&projected) {
            Ok(approval) => approval,
            Err(_) => {
                return error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "couldn't create that task",
                );
            }
        },
    };
    let projects: Vec<Value> = projected["projects"]
        .as_array()
        .map(|projects| {
            projects
                .iter()
                .map(|project| project["id"].clone())
                .collect()
        })
        .unwrap_or_default();
    let shown_opener = opened_by.clone();
    let options = TaskOptions {
        model_selection: start.clone(),
        quiet,
        device,
        opened_by,
        thread_id,
        routine_run_id: routine_run_id.clone(),
        ..TaskOptions::default()
    };
    let admit = |options: &mut TaskOptions| {
        let refused = |message: String| io::Error::new(io::ErrorKind::InvalidInput, message);
        if let Some(cwd) = &cwd {
            options.cwd = Some(checked_cwd(cwd).map_err(refused)?.ok_or_else(|| {
                refused(
                    "Choose an existing working folder, or omit cwd to use the bot's default"
                        .into(),
                )
            })?);
        }
        if let Some(project) = &project {
            if !project.is_string() || !projects.contains(project) {
                return Err(refused("projectId must belong to this bot".into()));
            }
            options.project_id = project
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
        }
        Ok(())
    };
    let task = match create_desktop_task_with(
        lease,
        bot_id,
        &title,
        send_id,
        select.then_some(&main),
        approval,
        options,
        admit,
    ) {
        Ok(TaskSave::Created(task)) => task,
        Ok(TaskSave::Existing(thread_id)) => {
            let Some(existing) = projected["tasks"]
                .as_array()
                .expect("validated task array")
                .iter()
                .find(|task| task["threadId"] == thread_id)
            else {
                return self::error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "couldn't create that task",
                );
            };
            return (
                StatusCode::OK,
                Json(json!({ "bot": projected, "task": existing })),
            )
                .into_response();
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return self::error(StatusCode::NOT_FOUND, "no such bot");
        }
        Err(error) if error.kind() == io::ErrorKind::InvalidInput => {
            return refuse(StatusCode::BAD_REQUEST, error.to_string());
        }
        Err(error) => {
            eprintln!("task creation failed: {error}");
            return self::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Couldn't save the new thread: OpenMausBot couldn't write bots.json.",
            );
        }
    };
    let mut wire = json!({
        "threadId": task.thread_id, "title": task.title, "createdAt": task.created_at, "updatedAt": task.created_at,
        "approvalMode": task.approval.approval_mode, "autoApprove": task.approval.auto_approve,
        "alwaysAllow": task.approval.always_allow, "unread": false,
        "activity": "idle", "busy": false, "modelSelection": projected["modelSelection"],
        "followsBotModel": start.is_none(), "waitingForTeammates": false,
    });
    if let Some(pick) = &start {
        wire["modelSelection"] = pick.clone();
    }
    for (key, value) in [
        ("cwd", task.cwd.as_ref()),
        ("projectId", task.project_id.as_ref()),
    ] {
        if let Some(value) = value {
            wire[key] = json!(value);
        }
    }
    if task.quiet == Some(true) {
        wire["quiet"] = json!(true);
    }
    if let Some(by) = shown_opener {
        wire["openedBy"] = by;
    }
    if let Some(run) = &routine_run_id {
        wire["routineRunId"] = json!(run);
    }
    if let Some(key) = task.creation_key() {
        wire["creationKey"] = json!(key);
    }
    projected["tasks"]
        .as_array_mut()
        .expect("validated task array")
        .insert(0, wire.clone());
    if select {
        projected["threadId"] = json!(task.thread_id);
        projected["messages"] = json!([]);
        projected["hasMore"] = json!(false);
        projected["activeLeafId"] = Value::Null;
        crate::workspace::projection::mirror_active_task(&mut projected);
    }
    let mut state = workspace.state.lock().expect("workspace lock");
    if let Some(mut stored) = writes.writable.stored() {
        let mut record = serde_json::to_value(&task).expect("serializable task");
        record["activity"] = wire["activity"].clone();
        record["busy"] = wire["busy"].clone();
        stored.prepend_task(bot_id, record);
        if select {
            stored
                .select(bot_id, &task.thread_id, &main, || Ok(()))
                .expect("new stored task");
        }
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
    let event = if select {
        projected.clone()
    } else {
        settings(&projected)
    };
    workspace.publish(&mut state, event);

    (
        StatusCode::CREATED,
        Json(json!({ "bot": projected, "task": wire })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn working_folder_is_resolved_like_node() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        let folder = format!(" {path}/./sub/../ ");
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        assert_eq!(checked_cwd(&json!(folder)), Ok(Some(path.to_owned())));
        assert_eq!(checked_cwd(&Value::Null), Ok(None));
        assert_eq!(checked_cwd(&json!(" \u{feff}")), Ok(None));
        assert_eq!(
            checked_cwd(&json!(5)),
            Err("working folder must be a path".into())
        );
        assert_eq!(
            checked_cwd(&json!("a/b")),
            Err("working folder must be an absolute path".into())
        );
        assert_eq!(
            checked_cwd(&json!(format!("{path}/missing"))),
            Err(format!("that folder doesn't exist: {path}/missing"))
        );
    }
}
