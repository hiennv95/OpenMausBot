use super::{
    FixtureRouter, OrderedState, Workspace, audit, fixture_turn, history, owned_read_router,
    projection,
};
use crate::desktop::Desktop;
use axum::extract::{DefaultBodyLimit, FromRequest, Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use omb_backend::registry::{
    BotReadChange, DesktopSendId, TaskSave, change_bot_thread_read, create_unselected_ask_task,
    recover_pending_bot_append, suggest_bot_thread_link,
};
use omb_backend::{thread_link::ThreadLink, workspace_lease::WorkspaceLease};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io;
use std::path::Path as FsPath;
use std::sync::Arc;
use tokio::sync::{Mutex, OwnedMutexGuard, Semaphore, watch};

mod admin_activity;
mod bot_api;
mod branch;
pub(super) mod folder;
mod notifications;
#[cfg(feature = "contract-fixture")]
mod presence;
mod room_tasks;
mod selection;
mod template;
mod template_export;
mod thread_metadata;
mod thread_read;

const MAX_PENDING_WRITES: usize = 16;

#[derive(Clone)]
struct TaskWrites {
    app: FixtureRouter,
    audit: Arc<audit::Audit>,
    lease: Arc<Mutex<WorkspaceLease>>,
    pending: Arc<Semaphore>,
    live: Arc<fixture_turn::TurnSlot>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CreateTask {
    title: Option<String>,
    select: bool,
    approval_mode: ApprovalMode,
    #[serde(default, deserialize_with = "present_value")]
    send_id: Option<Value>,
}

pub(super) fn present_value<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ApprovalMode {
    Ask,
}

async fn create(
    State(writes): State<TaskWrites>,
    Path(bot_id): Path<String>,
    request: Request,
) -> Response {
    if let Err(refusal) = writes
        .app
        .desktop
        .authorize_fixture_write(request.headers())
    {
        return crate::protocol::refusal_response(refusal);
    }
    let Ok(Json(CreateTask {
        title,
        select: false,
        approval_mode: ApprovalMode::Ask,
        send_id,
    })) = Json::<CreateTask>::from_request(request, &()).await
    else {
        return error(
            StatusCode::BAD_REQUEST,
            "task fixture requires select false and approvalMode ask",
        );
    };
    let Ok(send_id) = parse_send_id(send_id) else {
        return invalid_send_id();
    };
    let Ok(slot) = writes.pending.try_acquire_owned() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "workspace write in progress",
        );
    };
    let lease = writes.lease.lock_owned().await;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        persist(
            writes.app.workspace,
            lease,
            &bot_id,
            title.as_deref().unwrap_or_default(),
            send_id,
        )
    })
    .await
    .unwrap_or_else(|_| {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "couldn't create that task",
        )
    })
}

fn persist(
    workspace: Arc<Workspace>,
    mut lease: OwnedMutexGuard<WorkspaceLease>,
    bot_id: &str,
    title: &str,
    send_id: Option<DesktopSendId>,
) -> Response {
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
    let task = match create_unselected_ask_task(&mut lease, bot_id, title, send_id) {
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
        Err(error) => {
            eprintln!("fixture task write failed: {error}");
            return self::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "couldn't create that task",
            );
        }
    };
    let mut wire = json!({
        "threadId": task.thread_id, "title": task.title, "createdAt": task.created_at, "updatedAt": task.created_at,
        "approvalMode": "ask", "autoApprove": false, "alwaysAllow": [], "unread": false,
        "activity": "idle", "busy": false, "modelSelection": projected["modelSelection"],
        "followsBotModel": true, "waitingForTeammates": false,
    });
    if let Some(key) = task.creation_key() {
        wire["creationKey"] = json!(key);
    }
    projected["tasks"]
        .as_array_mut()
        .expect("validated task array")
        .insert(0, wire.clone());
    let mut event = projected.clone();
    let fields = event.as_object_mut().expect("validated bot object");
    for key in ["messages", "hasMore", "activeLeafId"] {
        fields.remove(key);
    }
    let mut state = workspace.state.lock().expect("workspace lock");
    let stored = state.snapshot["bots"]
        .as_array_mut()
        .expect("validated bots")
        .iter_mut()
        .find(|bot| bot["id"] == bot_id)
        .expect("bot ID is stable under the writer lease");
    *stored = projected.clone();
    workspace.publish(&mut state, event);

    (
        StatusCode::CREATED,
        Json(json!({ "bot": projected, "task": wire })),
    )
        .into_response()
}

pub(super) fn parse_send_id(raw: Option<Value>) -> Result<Option<DesktopSendId>, ()> {
    match raw {
        None => Ok(None),
        Some(Value::String(raw)) => DesktopSendId::parse(raw).map(Some).ok_or(()),
        Some(_) => Err(()),
    }
}

fn invalid_send_id() -> Response {
    error(
        StatusCode::BAD_REQUEST,
        "sendId must be a client-generated id",
    )
}

pub(super) fn apply_thread_read(
    lease: &WorkspaceLease,
    bot: &mut Value,
    thread: &str,
    change: BotReadChange<'_>,
) -> io::Result<bool> {
    let bot_id = bot["id"].as_str().expect("projected bot").to_owned();
    let tasks = bot["tasks"].as_array_mut().expect("projected tasks");
    let Some(task) = tasks.iter_mut().find(|task| task["threadId"] == thread) else {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no such task"));
    };
    let record = task.as_object_mut().expect("projected task");
    let mut replacement = record.clone();
    if !change.apply(&mut replacement) {
        return Ok(false);
    }
    change_bot_thread_read(lease, &bot_id, thread, change)?;
    *record = replacement;
    bot["unread"] = json!(tasks.iter().any(projection::counts_as_unread));
    Ok(true)
}

pub(super) fn publish_thread_activity_read_state(
    workspace: &Workspace,
    state: &mut OrderedState,
    lease: &WorkspaceLease,
    bot_id: &str,
    thread: &str,
    change: BotReadChange<'_>,
) {
    let Some(bot) = state.snapshot["bots"]
        .as_array_mut()
        .expect("projected bots")
        .iter_mut()
        .find(|bot| bot["id"] == bot_id)
    else {
        return;
    };
    match apply_thread_read(lease, bot, thread, change) {
        Ok(true) => {
            let visible = selection::settings(bot);
            workspace.publish(state, visible);
        }
        Ok(false) => (),
        Err(cause) => eprintln!("fixture thread read state failed: {cause}"),
    }
}

pub(super) fn publish_selected_branch(
    workspace: &Workspace,
    state: &mut OrderedState,
    bot_id: &str,
    thread: &str,
    leaf: &str,
) {
    let bot = state.snapshot["bots"]
        .as_array_mut()
        .expect("projected bots")
        .iter_mut()
        .find(|bot| bot["id"] == bot_id)
        .expect("saved branch bot");
    let index = bot["tasks"]
        .as_array()
        .expect("projected tasks")
        .iter()
        .position(|task| task["threadId"] == thread)
        .expect("saved branch task");
    bot["tasks"][index]["rewound"] = Value::Bool(true);
    if bot["threadId"] == thread {
        bot["activeLeafId"] = json!(leaf);
        projection::mirror_active_task(bot);
    }
    let whole = selection::settings(bot);
    let mut changed = whole.clone();
    changed["tasks"] = json!([whole["tasks"][index].clone()]);
    let event = json!({ "threadId": thread, "activeLeafId": leaf });
    workspace.publish_frame_to(state, "thread", event.clone(), Some(event));
    workspace.publish_thread_change(state, changed, whole);
}

pub(super) fn publish_suggested_link(
    workspace: &Workspace,
    state: &mut OrderedState,
    lease: &WorkspaceLease,
    bot_id: &str,
    thread: &str,
    suggestion: &ThreadLink,
) {
    let Some(bot) = state.snapshot["bots"]
        .as_array_mut()
        .expect("projected bots")
        .iter_mut()
        .find(|bot| bot["id"] == bot_id)
    else {
        return;
    };
    let Some((index, task)) = bot["tasks"]
        .as_array_mut()
        .expect("projected tasks")
        .iter_mut()
        .enumerate()
        .find(|(_, task)| task["threadId"] == thread)
    else {
        return;
    };
    let task = task.as_object_mut().expect("projected task");
    if !suggestion.can_suggest(task) {
        return;
    }
    match suggest_bot_thread_link(lease, bot_id, thread, suggestion) {
        Ok(true) => {
            suggestion.suggest(task);
        }
        Ok(false) => return,
        Err(cause) => {
            eprintln!("fixture conversation link suggestion failed: {cause}");
            return;
        }
    }
    let whole = selection::settings(bot);
    let mut changed = whole.clone();
    changed["tasks"] = json!([whole["tasks"][index].clone()]);
    workspace.publish_thread_change(state, changed, whole);
}

fn publish_read_notifications(
    workspace: &Workspace,
    state: &mut OrderedState,
    lease: &WorkspaceLease,
    thread: &str,
) -> io::Result<()> {
    let ids = history::History::read_thread_notifications(lease, thread)?;
    if !ids.is_empty() {
        workspace.publish_frame(
            state,
            "notifications.read",
            json!({ "threadId": thread, "ids": ids }),
        );
    }
    Ok(())
}

fn error(status: StatusCode, message: &'static str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

pub(super) fn router(
    desktop: Arc<Desktop>,
    dir: &FsPath,
    stopping: watch::Receiver<()>,
) -> io::Result<Router> {
    let mut lease = WorkspaceLease::acquire(dir)?;
    recover_pending_bot_append(&mut lease)?;
    let history = Arc::new(history::History::open(&lease)?);
    let mut fixture = projection::load(&lease, &history)?;
    let bots = fixture.snapshot["bots"].as_array().expect("projected bots");
    let recovered_bots = history.recover_interrupted_work(&lease, |owner, thread| {
        use history::QueueRecovery;
        match projection::owned_task(bots, owner, thread) {
            None => QueueRecovery::MissingThread,
            Some(task) if task["botApi"] == true => QueueRecovery::KeepForNode,
            Some(_) => QueueRecovery::LocalTurn,
        }
    })?;
    let groups = fixture.snapshot["groups"]
        .as_array()
        .expect("projected rooms");
    let recovered_rooms = history.recover_room_steers(&lease, |owner, thread| {
        groups.iter().any(|group| {
            group["id"] == owner
                && group["tasks"]
                    .as_array()
                    .expect("projected room tasks")
                    .iter()
                    .any(|task| task["threadId"] == thread)
        })
    })?;
    if recovered_bots || recovered_rooms {
        fixture = projection::load(&lease, &history)?;
    }
    let audit = Arc::new(audit::Audit::open(&lease)?);
    let lease = Arc::new(Mutex::new(lease));
    audit.start_retention(&lease, stopping.clone());
    let (app, reads) =
        owned_read_router(desktop, stopping, fixture, history.clone(), lease.clone());
    let pending = Arc::new(Semaphore::new(MAX_PENDING_WRITES));
    let live = Arc::new(fixture_turn::TurnSlot::default());
    let routes = reads
        .merge(audit::decision_router(app.clone(), audit.clone()))
        .merge(fixture_turn::router(
            app.clone(),
            audit.clone(),
            lease.clone(),
            pending.clone(),
            history,
            live.clone(),
        )?);
    let routes = routes.merge(
        Router::new()
            .route(
                "/api/bots/{id}",
                patch(thread_read::patch_bot).layer(DefaultBodyLimit::max(8192)),
            )
            .route(
                "/api/bots/{id}/read",
                post(thread_read::mark).layer(DefaultBodyLimit::max(8192)),
            )
            .route(
                "/api/bots/{id}/active-branch",
                post(branch::select).layer(DefaultBodyLimit::max(8192)),
            )
            .route("/api/notifications/read-all", post(notifications::read_all))
            .route("/api/notifications/clear", post(notifications::clear))
            .route(
                "/api/notifications/{id}/read",
                post(notifications::read_one),
            )
            .route(
                "/api/bots/{id}/bot-api",
                get(bot_api::root).post(bot_api::root),
            )
            .route("/api/bots/{id}/bot-api/{action}", post(bot_api::action))
            .route(
                "/api/groups/{id}/tasks",
                post(room_tasks::create).layer(DefaultBodyLimit::max(8192)),
            )
            .route("/api/groups/{id}/tasks/{thread}", post(room_tasks::switch))
            .route("/api/share/import", post(template::install))
            .route(
                "/api/share/export",
                post(template_export::create).layer(DefaultBodyLimit::max(8192)),
            )
            .route("/api/share/{id}", get(template_export::details))
            .route("/api/share/{id}/download", get(template_export::download))
            .route(
                "/api/share/{id}/save",
                post(template_export::save).layer(DefaultBodyLimit::max(8192)),
            )
            .route(
                "/api/bots/{id}/tasks",
                post(create).layer(DefaultBodyLimit::max(8192)),
            )
            .route(
                "/api/bots/{id}/tasks/{thread}",
                post(selection::switch)
                    .patch(thread_metadata::patch)
                    .layer(DefaultBodyLimit::max(8192)),
            )
            .with_state(TaskWrites {
                app: app.clone(),
                audit,
                lease,
                pending,
                live,
            }),
    );
    #[cfg(feature = "contract-fixture")]
    let routes = routes.merge(presence::router(app, dir));
    Ok(routes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(len: usize) -> Value {
        Value::String("a".repeat(len))
    }

    #[test]
    fn send_id_validation_matches_the_differential_matrix() {
        assert!(parse_send_id(None).unwrap().is_none());
        for len in [16, 32, 80] {
            assert_eq!(
                parse_send_id(Some(id(len))).unwrap().unwrap().as_str(),
                "a".repeat(len)
            );
        }
        // The differential rejects explicit null, non-strings, and lengths
        // outside 16..=80 with the same 400 on both backends.
        assert!(parse_send_id(Some(Value::Null)).is_err());
        assert!(parse_send_id(Some(Value::Bool(false))).is_err());
        assert!(parse_send_id(Some(id(15))).is_err());
        assert!(parse_send_id(Some(id(81))).is_err());
        assert!(parse_send_id(Some(Value::String("too-short".into()))).is_err());
        assert!(parse_send_id(Some(Value::String("has space in it ok!!".into()))).is_err());
    }

    // The fixture contract only accepts an explicit unselected Ask task:
    // anything else fails the same 400 the differential asserts for
    // approvalMode full, without depending on the Node policy behind it.
    #[test]
    fn create_task_body_matches_the_fixture_contract() {
        for raw in [
            r#"{"select":false,"approvalMode":"ask"}"#,
            r#"{"title":"t","select":false,"approvalMode":"ask"}"#,
            r#"{"select":false,"approvalMode":"ask","sendId":"0123456789abcdef"}"#,
        ] {
            assert!(
                serde_json::from_str::<CreateTask>(raw).is_ok(),
                "accept {raw}"
            );
        }
        // select:true parses but the create handler's `select: false`
        // pattern turns it into the same 400; serde cannot see that layer.
        for raw in [
            r#"{"select":false,"approvalMode":"full"}"#,
            r#"{"select":false}"#,
            r#"{"approvalMode":"ask"}"#,
            r#"{"select":false,"approvalMode":"ask","extra":1}"#,
            r#"{"select":"false","approvalMode":"ask"}"#,
            r#"{"select":false,"approvalMode":"ask","title":7}"#,
            r#"[]"#,
        ] {
            assert!(
                serde_json::from_str::<CreateTask>(raw).is_err(),
                "reject {raw}"
            );
        }
    }
}
