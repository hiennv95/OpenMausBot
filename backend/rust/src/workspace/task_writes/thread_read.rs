use super::{
    TaskWrites, apply_thread_read, error,
    selection::{INVALID_MAIN, choose_main},
    settings,
};
use crate::desktop::FixturePeer;
use crate::workspace::{
    projection::is_open,
    writable::{failed, wire_reply},
};
use axum::Json;
use axum::extract::{FromRequest, Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use omb_backend::registry::BotReadChange;
use serde_json::Value;

pub(super) async fn patch_bot(
    State(writes): State<TaskWrites>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    if let Err(refusal) = writes
        .app
        .desktop
        .authorize_fixture_write(request.headers())
    {
        return crate::protocol::refusal_response(refusal);
    }
    let Ok(Json(body)) = Json::<Value>::from_request(request, &()).await else {
        return error(StatusCode::BAD_REQUEST, "fixture requires an unread mark");
    };
    let patch = match body
        .as_object()
        .filter(|fields| fields.len() == 1)
        .and_then(|fields| fields.get("mainThreadChoice"))
    {
        Some(Value::Null) => BotPatch::Main(None),
        Some(Value::String(thread)) => BotPatch::Main(Some(thread.clone())),
        Some(_) => return error(INVALID_MAIN.0, INVALID_MAIN.1),
        None => match serde_json::from_value::<ManualMark>(body) {
            Ok(mark) => BotPatch::Unread(mark.unread),
            Err(_) => return error(StatusCode::BAD_REQUEST, "fixture requires an unread mark"),
        },
    };
    let Ok(permit) = writes.pending.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        writes
            .live
            .with_write_lease(&writes.lease, |lease| {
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
                let unread = match patch {
                    BotPatch::Main(choice) => {
                        let response = match choose_main(lease, bot, id.as_str(), choice.as_deref())
                        {
                            Ok(bot) => bot,
                            Err((status, message)) => return error(status, message),
                        };
                        workspace.publish(&mut state, response.clone());
                        return wire_reply(response, FixturePeer::Local);
                    }
                    BotPatch::Unread(unread) => unread,
                };
                let Some(thread) = manual_mark_target(bot, unread) else {
                    return wire_reply(settings(bot), FixturePeer::Local);
                };
                let thread = thread.to_owned();
                let hold;
                let change = if unread {
                    let history = &writes
                        .app
                        .snapshot_history
                        .as_ref()
                        .expect("stored workspace")
                        .history;
                    hold = match history.held_from(&thread) {
                        Ok(position) => position,
                        Err(_) => return failed(),
                    };
                    BotReadChange::Hold(&hold)
                } else {
                    BotReadChange::Read(None)
                };
                let Ok(changed) = apply_thread_read(lease, bot, &thread, change) else {
                    return failed();
                };
                let bot = settings(bot);
                if changed {
                    workspace.publish(&mut state, bot.clone());
                }
                wire_reply(bot, FixturePeer::Local)
            })
            .unwrap_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())
    })
    .await
    .unwrap_or_else(|_| failed())
}

fn manual_mark_target(bot: &Value, unread: bool) -> Option<&str> {
    let selected = bot["threadId"].as_str().expect("selected thread");
    if !unread {
        return Some(selected);
    }
    let tasks = bot["tasks"].as_array().expect("projected tasks");
    if tasks
        .iter()
        .any(|task| task["threadId"] == selected && is_open(task))
    {
        return Some(selected);
    }
    let main = bot["mainThreadId"].as_str()?;
    tasks
        .iter()
        .any(|task| task["threadId"] == main && is_open(task))
        .then_some(main)
}

enum BotPatch {
    Main(Option<String>),
    Unread(bool),
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ManualMark {
    unread: bool,
}
