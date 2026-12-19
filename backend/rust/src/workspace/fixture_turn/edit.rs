use super::{PreparedSend, TurnRouter, error, start_prepared};
use crate::{desktop::FixturePeer, workspace::turn_text::chat_body};
use axum::{
    extract::{Path, Request, State},
    http::StatusCode,
    response::Response,
};
use omb_backend::companion::direct::origin::CompanionEdit;
use serde_json::{Map, Value};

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
    bot: &str,
    message: &str,
    body: &Map<String, Value>,
    peer: &FixturePeer,
) -> Result<PreparedSend, Box<Response>> {
    let edit = super::super::edit_request::inspect(
        &app.app.workspace,
        &app.history,
        bot,
        message,
        body,
        peer,
    )
    .await?;
    Ok(PreparedSend {
        target: edit.target,
        text: edit.text,
        send_id: edit.send_id,
        edit: Some(edit.source),
    })
}
