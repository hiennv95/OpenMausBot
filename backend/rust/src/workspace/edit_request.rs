use super::{
    history::{EditSource, History, ReplyTarget, SendReceipt},
    turn_target::{TurnTarget, reply_target_gone, task_thread},
    turn_text::{DataContext, TurnText, parse_send_id, typed_text},
    writable::{error, failed, is_task_id, unpinned_client_refusal},
};
use crate::desktop::FixturePeer;
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use omb_backend::registry::DesktopSendId;
use serde_json::{Map, Value, json};

pub(super) struct PreparedEdit {
    pub target: TurnTarget,
    pub text: TurnText,
    pub send_id: Option<DesktopSendId>,
    pub source: EditSource,
}

fn api_thread_refusal() -> Response {
    error(
        StatusCode::CONFLICT,
        "Bot API conversation requires Node execution",
    )
}

pub(super) async fn inspect(
    workspace: &super::Workspace,
    history: &std::sync::Arc<History>,
    id: &str,
    message: &str,
    body: &Map<String, Value>,
    peer: &FixturePeer,
) -> Result<PreparedEdit, Box<Response>> {
    let (thread, busy, target) = {
        let state = workspace.state.lock().expect("workspace lock");
        let bot = state.snapshot["bots"]
            .as_array()
            .expect("projected bots")
            .iter()
            .find(|bot| bot["id"] == id)
            .ok_or_else(|| error(StatusCode::NOT_FOUND, "no such bot"))?;
        let tasks = bot["tasks"].as_array().expect("projected tasks");
        let requested = match body.get("threadId") {
            None => {
                if let Some(refusal) = unpinned_client_refusal(peer, tasks.len()) {
                    return Err(refusal.into());
                }
                None
            }
            Some(Value::String(thread)) if is_task_id(thread) => Some(thread.clone()),
            _ => return Err(error(StatusCode::BAD_REQUEST, "threadId must be a task id").into()),
        };
        let thread = task_thread(bot, requested)
            .map_err(|()| error(StatusCode::NOT_FOUND, "no such task"))?;
        let task = tasks
            .iter()
            .find(|task| task["threadId"] == thread)
            .expect("resolved task");
        (thread, task["busy"] == true, TurnTarget::local(id, task))
    };
    let text = match body.get("text") {
        None | Some(Value::Null) => "",
        Some(Value::String(text)) => text,
        _ => return Err(error(StatusCode::BAD_REQUEST, "text must be a string").into()),
    };
    let text = typed_text(text).map_err(|message| error(StatusCode::BAD_REQUEST, message))?;
    let (history, lookup_thread, lookup_message, bot) = (
        history.clone(),
        thread.clone(),
        message.to_owned(),
        id.to_owned(),
    );
    let send_id_input = body.get("sendId").cloned();
    let words = text.to_owned();
    let (source, reply, send_id, receipt) = tokio::task::spawn_blocking(move || {
        let source = history
            .edit_source(&lookup_thread, &lookup_message)
            .map_err(|_| failed())?
            .ok_or_else(|| error(StatusCode::NOT_FOUND, "only user messages can be edited"))?;
        let send_id = parse_send_id(send_id_input).map_err(|()| {
            error(
                StatusCode::BAD_REQUEST,
                "sendId must be a client-generated id",
            )
        })?;
        let receipt = match &send_id {
            Some(key) => history
                .receipt(&bot, &lookup_thread, key.as_str())
                .map_err(|_| failed())?,
            None => SendReceipt::New,
        };
        let reply = source
            .reply_to(&words)
            .map(|id| history.reply_target(&lookup_thread, id))
            .transpose()
            .map_err(|_| failed())?;
        Ok::<_, Box<Response>>((source, reply, send_id, receipt))
    })
    .await
    .map_err(|_| failed())??;
    match receipt {
        SendReceipt::New => (),
        SendReceipt::Accepted(row) if source.is_retry_of(&row, text) => {
            return Err((
                StatusCode::ACCEPTED,
                Json(json!({ "ok": true, "message": row })),
            )
                .into_response()
                .into());
        }
        _ => {
            return Err(error(
                StatusCode::CONFLICT,
                "sendId already belongs to another message",
            )
            .into());
        }
    }
    if busy {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({
                "error": "the thread is working — stop it before editing",
                "errorKey": "serverError.chat.busyEdit",
            })),
        )
            .into_response()
            .into());
    }
    let target = target.ok_or_else(api_thread_refusal)?;
    let reply = match reply {
        None => None,
        Some(ReplyTarget::Found(reply)) => Some(reply),
        Some(ReplyTarget::Missing) => return Err(reply_target_gone().into()),
        Some(ReplyTarget::Unsupported) => {
            return Err(error(StatusCode::CONFLICT, "this reply requires Node").into());
        }
    };
    if source.requires_api_retry(text) {
        return Err(error(StatusCode::CONFLICT, "this retry requires Node").into());
    }
    let context = DataContext::parse(body.get("dataContext"))
        .and_then(|supplied| {
            if supplied.is_some() {
                Ok(supplied)
            } else {
                source.retained_context(text)
            }
        })
        .map_err(|message| error(StatusCode::BAD_REQUEST, message))?;
    Ok(PreparedEdit {
        target,
        text: TurnText {
            text: text.to_owned(),
            context,
            line: None,
            reply,
        },
        send_id,
        source,
    })
}
