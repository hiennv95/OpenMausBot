use super::{ConversationWrites, error, settings};
use crate::workspace::turn_text::{parse_send_id, present_value};
use axum::extract::{DefaultBodyLimit, FromRequest, Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use omb_backend::registry::{DesktopSendId, TaskApproval, TaskSave, create_desktop_task};
use omb_backend::workspace_lease::WorkspaceLease;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use std::io;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CreateTask {
    title: Option<String>,
    #[serde(default, deserialize_with = "present_value")]
    select: Option<Value>,
    #[serde(default, deserialize_with = "present_approval_mode")]
    approval_mode: Option<ApprovalMode>,
    #[serde(default, deserialize_with = "present_value")]
    send_id: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ApprovalMode {
    Ask,
}

fn present_approval_mode<'de, D: Deserializer<'de>>(
    input: D,
) -> Result<Option<ApprovalMode>, D::Error> {
    ApprovalMode::deserialize(input).map(Some)
}

pub(in crate::workspace) fn router(writes: ConversationWrites) -> Router {
    Router::new()
        .route(
            "/api/bots/{id}/tasks",
            post(create).layer(DefaultBodyLimit::max(8192)),
        )
        .with_state(writes)
}

pub(in crate::workspace) async fn create(
    State(writes): State<ConversationWrites>,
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
        select,
        approval_mode,
        send_id,
    })) = Json::<CreateTask>::from_request(request, &()).await
    else {
        return error(StatusCode::BAD_REQUEST, "unsupported task creation request");
    };
    let select = match select {
        None => None,
        Some(Value::Bool(select)) => Some(select),
        Some(_) => return error(StatusCode::BAD_REQUEST, "select must be a boolean"),
    };
    let Ok(send_id) = parse_send_id(send_id) else {
        return error(
            StatusCode::BAD_REQUEST,
            "sendId must be a client-generated id",
        );
    };
    let Some(slot) = writes.slot() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "workspace write in progress",
        );
    };
    let mut lease = writes.writable.lease.clone().lock_owned().await;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        persist(
            &writes,
            &mut lease,
            &bot_id,
            title.as_deref().unwrap_or_default(),
            send_id,
            select,
            approval_mode,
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
    writes: &ConversationWrites,
    lease: &mut WorkspaceLease,
    bot_id: &str,
    title: &str,
    send_id: Option<DesktopSendId>,
    select: Option<bool>,
    approval_mode: Option<ApprovalMode>,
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
    if (select.is_none() || approval_mode.is_none())
        && projected
            .get("newThreadModel")
            .is_some_and(|pick| !pick.is_null() && pick != &projected["modelSelection"])
    {
        return error(
            StatusCode::CONFLICT,
            "A saved model pick for new tasks is unsupported",
        );
    }
    let select = select.unwrap_or(true);
    let main = projected["mainThreadId"]
        .as_str()
        .expect("projected main thread")
        .to_owned();
    let approval = match approval_mode {
        Some(ApprovalMode::Ask) => TaskApproval::ask(),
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
    let task = match create_desktop_task(
        lease,
        bot_id,
        title,
        send_id,
        select.then_some(&main),
        approval,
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
        Err(error) => {
            eprintln!("task creation failed: {error}");
            return self::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "couldn't create that task",
            );
        }
    };
    let mut wire = json!({
        "threadId": task.thread_id, "title": task.title, "createdAt": task.created_at, "updatedAt": task.created_at,
        "approvalMode": task.approval.approval_mode, "autoApprove": task.approval.auto_approve,
        "alwaysAllow": task.approval.always_allow, "unread": false,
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
    fn create_task_body_matches_the_fixture_contract() {
        for raw in [
            r#"{"select":false,"approvalMode":"ask"}"#,
            r#"{"select":true,"approvalMode":"ask"}"#,
            r#"{}"#,
            r#"{"select":false}"#,
            r#"{"approvalMode":"ask"}"#,
            r#"{"title":"t","select":false,"approvalMode":"ask"}"#,
            r#"{"select":false,"approvalMode":"ask","sendId":"0123456789abcdef"}"#,
        ] {
            assert!(
                serde_json::from_str::<CreateTask>(raw).is_ok(),
                "accept {raw}"
            );
        }
        for raw in [
            r#"{"select":false,"approvalMode":"full"}"#,
            r#"{"select":false,"approvalMode":null}"#,
            r#"{"select":false,"approvalMode":"ask","extra":1}"#,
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
