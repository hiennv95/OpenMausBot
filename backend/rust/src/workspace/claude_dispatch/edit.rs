use super::{Dispatch, Launch, error, recover_stop};
use crate::desktop::FixturePeer;
use crate::workspace::{
    edit_request,
    history::History,
    turn_text::chat_body,
    writable::{ConversationWrites, failed, publish_selected_branch},
};
use axum::{
    Json,
    extract::{Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) async fn edit(
    State((dispatch, conversations)): State<(Dispatch, ConversationWrites)>,
    Path((bot, message)): Path<(String, String)>,
    request: Request,
) -> Response {
    #[cfg(feature = "companion-direct")]
    let paired = request
        .extensions()
        .get::<omb_backend::companion::direct::origin::CompanionEdit>()
        .is_some();
    #[cfg(not(feature = "companion-direct"))]
    let paired = false;
    let peer = if paired {
        FixturePeer::Companion
    } else {
        match conversations
            .app
            .desktop
            .authorize_fixture_mutation(request.headers())
        {
            Ok(peer) => peer,
            Err(refusal) => return crate::protocol::refusal_response(refusal),
        }
    };
    let Some(slot) = conversations.slot() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "workspace write in progress",
        );
    };
    let body = match chat_body(request).await {
        Ok(Value::Object(body)) => body,
        Ok(_) => return error(StatusCode::BAD_REQUEST, "body must be a JSON object"),
        Err(response) => return *response,
    };
    let held = conversations.writable.lease.clone().lock_owned().await;
    let prepared = match edit_request::inspect(
        &conversations.app.workspace,
        &conversations.history,
        &bot,
        &message,
        &body,
        &peer,
    )
    .await
    {
        Ok(prepared) => prepared,
        Err(response) => return *response,
    };
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        if let Some(refusal) =
            crate::workspace::turn_target::pause_refusal(&conversations.app.workspace, &held, &bot)
        {
            return refusal;
        }
        if let Some(refusal) = crate::workspace::turn_target::no_engine_refusal(
            &conversations.app.workspace,
            &held,
            &prepared.target,
        ) {
            return refusal;
        }
        let turn_id = Uuid::new_v4().to_string();
        let Some(registered) =
            dispatch
                .active
                .register(&prepared.target.bot_id, &prepared.target.thread, &turn_id)
        else {
            return busy();
        };
        if recover_stop(&conversations, &held, &prepared.target, None).is_err() {
            return error(StatusCode::CONFLICT, "this task has an unsettled Stop");
        }
        let (user, created_at) = match History::start_edit(
            &held,
            &prepared.target.bot_id,
            &prepared.target.thread,
            prepared.source,
            &prepared.text,
            prepared.send_id.as_ref().map(|id| id.as_str()),
        ) {
            Ok(started) => started,
            Err(_) => return failed(),
        };
        {
            let workspace = &conversations.app.workspace;
            let mut state = workspace.state.lock().expect("workspace lock");
            publish_selected_branch(
                workspace,
                &mut state,
                &prepared.target.bot_id,
                &prepared.target.thread,
                user["id"].as_str().expect("edit id"),
            );
        }
        let launch = Launch {
            user,
            earlier: Vec::new(),
            created_at,
            queue_ids: Vec::new(),
            registered,
            turn_id,
            edited: true,
        };
        dispatch.launch(conversations, held, prepared.target, prepared.text, launch)
    })
    .await
    .unwrap_or_else(|_| failed())
}

fn busy() -> Response {
    (StatusCode::CONFLICT, Json(json!({"error":"the thread is working — stop it before editing","errorKey":"serverError.chat.busyEdit"}))).into_response()
}
