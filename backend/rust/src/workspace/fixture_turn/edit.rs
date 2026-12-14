use super::{
    PreparedSend, SendReceipt, TurnRouter, TurnTarget, api_thread_refusal, error, failed,
    is_task_id, start_prepared, task_thread, typed_text, unpinned_client_refusal,
};
use crate::{
    desktop::FixturePeer,
    workspace::{
        task_writes::parse_send_id,
        turn_text::{DataContext, TurnText, chat_body},
    },
};
use axum::{
    Json,
    extract::{Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use omb_backend::companion::direct::origin::CompanionEdit;
use serde_json::{Map, Value, json};

pub(super) async fn edit(
    State(app): State<TurnRouter>,
    Path((bot, message)): Path<(String, String)>,
    request: Request,
) -> Response {
    let peer = if request.extensions().get::<CompanionEdit>().is_some() {
        FixturePeer::Companion
    } else {
        match app
            .app
            .desktop
            .authorize_fixture_mutation(request.headers())
        {
            Ok(peer) => peer,
            Err(refusal) => return crate::protocol::refusal_response(refusal),
        }
    };
    let Ok(slot) = app.pending.clone().try_acquire_owned() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "workspace write in progress",
        );
    };
    let body = match chat_body(request).await {
        Ok(Value::Object(body)) => body,
        Ok(_) => return error(StatusCode::BAD_REQUEST, "body must be a JSON object"),
        Err(refusal) => return *refusal,
    };
    let lease = loop {
        let accepted = app.live.accepted.notified();
        if let Ok(lease) = app.lease.clone().try_lock_owned() {
            break lease;
        }
        if let Err(response) = inspect(&app, &bot, &message, &body, &peer).await {
            return *response;
        }
        tokio::select! {
            lease = app.lease.clone().lock_owned() => break lease,
            () = accepted => {}
        }
    };
    let target = match inspect(&app, &bot, &message, &body, &peer).await {
        Ok(prepared) => prepared,
        Err(response) => return *response,
    };
    start_prepared(app, lease, slot, target).await
}

async fn inspect(
    app: &TurnRouter,
    id: &str,
    message: &str,
    body: &Map<String, Value>,
    peer: &FixturePeer,
) -> Result<PreparedSend, Box<Response>> {
    let (thread, busy, target) = {
        let state = app.app.workspace.state.lock().expect("workspace lock");
        let bot = state.snapshot["bots"]
            .as_array()
            .expect("projected bots")
            .iter()
            .find(|bot| bot["id"] == id)
            .ok_or_else(|| Box::new(error(StatusCode::NOT_FOUND, "no such bot")))?;
        let tasks = bot["tasks"].as_array().expect("projected tasks");
        let requested = match body.get("threadId") {
            None => {
                if let Some(refusal) = unpinned_client_refusal(peer, tasks.len()) {
                    return Err(Box::new(refusal));
                }
                None
            }
            Some(Value::String(thread)) if is_task_id(thread) => Some(thread.clone()),
            _ => {
                return Err(Box::new(error(
                    StatusCode::BAD_REQUEST,
                    "threadId must be a task id",
                )));
            }
        };
        let thread = task_thread(bot, requested)
            .map_err(|()| Box::new(error(StatusCode::NOT_FOUND, "no such task")))?;
        let task = tasks
            .iter()
            .find(|task| task["threadId"] == thread)
            .expect("resolved task");
        (thread, task["busy"] == true, TurnTarget::local(id, task))
    };
    let text = match body.get("text") {
        None | Some(Value::Null) => "",
        Some(Value::String(text)) => text,
        _ => {
            return Err(Box::new(error(
                StatusCode::BAD_REQUEST,
                "text must be a string",
            )));
        }
    };
    let text =
        typed_text(text).map_err(|message| Box::new(error(StatusCode::BAD_REQUEST, message)))?;
    let (history, lookup_thread, lookup_message, bot) = (
        app.history.clone(),
        thread.clone(),
        message.to_owned(),
        id.to_owned(),
    );
    let send_id_input = body.get("sendId").cloned();
    let (source, send_id, receipt) = tokio::task::spawn_blocking(move || {
        let source = history
            .edit_source(&lookup_thread, &lookup_message)
            .map_err(|_| Box::new(failed()))?
            .ok_or_else(|| {
                Box::new(error(
                    StatusCode::NOT_FOUND,
                    "only user messages can be edited",
                ))
            })?;
        let send_id = parse_send_id(send_id_input).map_err(|()| {
            Box::new(error(
                StatusCode::BAD_REQUEST,
                "sendId must be a client-generated id",
            ))
        })?;
        let receipt = match &send_id {
            Some(key) => history
                .receipt(&bot, &lookup_thread, key.as_str())
                .map_err(|_| Box::new(failed()))?,
            None => SendReceipt::New,
        };
        Ok::<_, Box<Response>>((source, send_id, receipt))
    })
    .await
    .map_err(|_| Box::new(failed()))??;
    match receipt {
        SendReceipt::New => (),
        SendReceipt::Accepted(row) if source.is_retry_of(&row, text) => {
            return Err(Box::new(
                (
                    StatusCode::ACCEPTED,
                    Json(json!({ "ok": true, "message": row })),
                )
                    .into_response(),
            ));
        }
        _ => {
            return Err(Box::new(error(
                StatusCode::CONFLICT,
                "sendId already belongs to another message",
            )));
        }
    }
    if busy {
        return Err(Box::new(
            (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "the thread is working — stop it before editing",
                    "errorKey": "serverError.chat.busyEdit",
                })),
            )
                .into_response(),
        ));
    }
    let target = target.ok_or_else(|| Box::new(api_thread_refusal()))?;
    if source.requires_api_retry(text) {
        return Err(Box::new(error(
            StatusCode::CONFLICT,
            "this retry requires Node",
        )));
    }
    let context = DataContext::parse(body.get("dataContext"))
        .and_then(|supplied| {
            if supplied.is_some() {
                Ok(supplied)
            } else {
                source.retained_context(text)
            }
        })
        .map_err(|message| Box::new(error(StatusCode::BAD_REQUEST, message)))?;
    Ok(PreparedSend {
        target,
        text: TurnText {
            text: text.to_owned(),
            context,
        },
        send_id,
        edit: Some(source),
    })
}
