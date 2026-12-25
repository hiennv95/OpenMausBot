use super::claude_dispatch::SendOrigin;
use super::{
    Workspace,
    history::{ReplyTarget, StoredReceipt},
    turn_text::{
        DataContext, FollowUp, Send, TurnText, chat_body, is_companion_send, parse_send_id,
        send_text,
    },
    writable::{ConversationWrites, is_task_id, unpinned_client_refusal},
};
use crate::desktop::FixturePeer;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use omb_backend::companion::{DATA_MESSAGE_BODY_LIMIT, MESSAGE_BODY_ERROR};
use omb_backend::engine::provider_fleet::provider_fleet;
use omb_backend::{registry::DesktopSendId, workspace_lease::WorkspaceLease};
use serde_json::{Value, json};
use std::io;

#[derive(Clone)]
struct SendState {
    conversations: ConversationWrites,
    dispatch: Option<super::claude_dispatch::Dispatch>,
}

pub(super) fn receipt_router(
    conversations: ConversationWrites,
    audit: std::sync::Arc<super::audit::Audit>,
    harness: super::HarnessLink,
) -> Router {
    let state = SendState {
        conversations,
        dispatch: super::claude_dispatch::Dispatch::opt_in(audit, harness),
    };
    if let Some(dispatch) = &state.dispatch {
        state
            .conversations
            .app
            .workspace
            .runs
            .bind_turns(state.conversations.clone(), dispatch.clone());
        state
            .conversations
            .app
            .workspace
            .coordinator
            .bind_turns(state.conversations.clone(), dispatch.clone());
        if let Some(automation) = state.conversations.app.workspace.automation.get() {
            automation.bind_turns(state.conversations.clone(), dispatch.clone());
        }
    }
    let routes = Router::new()
        .route(
            "/api/bots/{id}/messages",
            post(replay_send).layer(DefaultBodyLimit::max(DATA_MESSAGE_BODY_LIMIT)),
        )
        .with_state(state.clone());
    let routes = routes.merge(super::bot_lifecycle::router(
        state.conversations.clone(),
        state.dispatch.clone(),
    ));
    let routes = routes.merge(super::bot_pause::router(
        state.conversations.clone(),
        state.dispatch.clone(),
    ));
    if let Some(dispatch) = state.dispatch {
        routes.merge(dispatch.stop_router(state.conversations))
    } else {
        super::claude_dispatch::end_leftover_engines(&state.conversations);
        routes
    }
}

async fn replay_send(
    State(state): State<SendState>,
    Path(bot): Path<String>,
    request: Request,
) -> Response {
    match replay_receipt(state, bot, request).await {
        Ok(response) => response,
        Err(response) => *response,
    }
}

async fn replay_receipt(
    state: SendState,
    bot: String,
    request: Request,
) -> Result<Response, Box<Response>> {
    let conversations = state.conversations;
    let app = &conversations.app;
    let peer = conversations
        .peer(request.headers(), is_companion_send(&request))
        .map_err(crate::protocol::refusal_response)?;
    let slot = conversations.slot().ok_or_else(|| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "workspace write in progress",
        )
    })?;
    let body: Send = serde_json::from_value(chat_body(request).await?)
        .map_err(|_| error(StatusCode::BAD_REQUEST, MESSAGE_BODY_ERROR))?;
    let text = send_text(&body.text).map_err(|message| error(StatusCode::BAD_REQUEST, message))?;
    let follow_up = FollowUp::parse(body.follow_up.as_ref()).map_err(|_| {
        error(
            StatusCode::BAD_REQUEST,
            "followUp must be steer, queue or restart",
        )
    })?;
    let context = DataContext::parse(body.data_context.as_ref())
        .map_err(|message| error(StatusCode::BAD_REQUEST, message))?;
    let reply_to = match body.reply_to_id.as_ref() {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) => Some(id.clone()).filter(|id| !id.is_empty()),
        Some(_) => {
            return Err(error(StatusCode::BAD_REQUEST, "replyToId must be a message id").into());
        }
    };
    let mut text = TurnText {
        text: text.to_owned(),
        context,
        line: None,
        reply: None,
    };
    let ResolvedSend {
        thread,
        send_id,
        target,
    } = resolve_send(&app.workspace, &bot, &body, &peer)?;
    let response = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        if let Some(id) = reply_to {
            text.reply = match conversations.history.reply_target(&thread, &id) {
                Ok(ReplyTarget::Found(reply)) => Some(reply),
                Ok(ReplyTarget::Missing) => return reply_target_gone(),
                Err(_) => return dispatch_unavailable(),
            };
        }
        let receipt = match send_id.as_ref() {
            Some(id) => conversations
                .history
                .stored_bot_receipt(&bot, &thread, id.as_str()),
            None => Ok(StoredReceipt::New),
        };
        match receipt {
            Ok(StoredReceipt::Accepted(row)) if text.matches_receipt(&row) => {
                accepted(&thread, row)
            }
            Ok(StoredReceipt::Accepted(_)) => error(
                StatusCode::CONFLICT,
                "sendId already belongs to another message",
            ),
            Ok(StoredReceipt::Cancelled) => error(
                StatusCode::CONFLICT,
                "this queued sendId was cancelled; send a new message to try again",
            ),
            Ok(StoredReceipt::New) => {
                if let Some(target) = target {
                    let held = conversations.writable.lease.clone().blocking_lock_owned();
                    if let Some(refusal) =
                        pause_refusal(&conversations.app.workspace, &held, &target.bot_id)
                    {
                        return refusal;
                    }
                    if let Some(refusal) =
                        no_engine_refusal(&conversations.app.workspace, &held, &target)
                    {
                        return refusal;
                    }
                    if let Some(dispatch) = state.dispatch {
                        return dispatch.start(
                            conversations,
                            held,
                            target,
                            text,
                            SendOrigin {
                                send_id: send_id.as_ref(),
                                follow_up,
                                peer,
                            },
                        );
                    }
                }
                dispatch_unavailable()
            }
            Ok(StoredReceipt::Followup(..)) => send_id
                .as_ref()
                .and_then(|id| {
                    conversations
                        .history
                        .receipt(&bot, &thread, id.as_str())
                        .ok()
                })
                .map_or_else(dispatch_unavailable, |receipt| {
                    super::claude_dispatch::steer::replay(receipt, &thread, &text)
                }),
            Err(_) => error(
                StatusCode::SERVICE_UNAVAILABLE,
                "message receipt could not be read",
            ),
        }
    })
    .await
    .unwrap_or_else(|_| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "message receipt could not be read",
        )
    });
    Ok(response)
}

pub(super) fn reply_target_gone() -> Response {
    error(
        StatusCode::NOT_FOUND,
        "the message being replied to is no longer available",
    )
}

pub(super) fn no_engine_refusal(
    workspace: &Workspace,
    lease: &WorkspaceLease,
    target: &TurnTarget,
) -> Option<Response> {
    let instance = {
        let state = workspace.state.lock().expect("workspace lock");
        let bot = state.snapshot["bots"]
            .as_array()?
            .iter()
            .find(|bot| bot["id"] == target.bot_id)?;
        let task = bot["tasks"]
            .as_array()?
            .iter()
            .find(|task| task["threadId"] == target.thread)?;
        task["modelSelection"]["instanceId"]
            .as_str()
            .or_else(|| bot["modelSelection"]["instanceId"].as_str())?
            .to_owned()
    };
    let unavailable = instance.is_empty()
        || lease
            .open_root()
            .and_then(|root| super::provider_settings::read_config(&root))
            .ok()
            .and_then(|config| provider_fleet(&config).ok())
            .is_some_and(|fleet| fleet.instances.iter().all(|entry| entry.id != instance));
    unavailable.then(|| {
        (
            StatusCode::CONFLICT,
            Json(json!({
                "error": format!("provider instance \"{instance}\" is unavailable — pick another model in settings"),
            })),
        )
            .into_response()
    })
}

pub(super) fn accepted(thread: &str, row: Value) -> Response {
    let mut result = json!({ "ok": true, "threadId": thread, "message": row });
    if result["message"]["steered"] == true {
        result["steered"] = json!(true);
    }
    (StatusCode::ACCEPTED, Json(result)).into_response()
}

pub(super) fn dispatch_unavailable() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "message dispatch is unavailable",
    )
}

#[derive(Clone)]
pub(super) struct TurnTarget {
    pub(super) bot_id: String,
    pub(super) thread: String,
}

impl TurnTarget {
    pub(super) fn local(bot_id: &str, task: &Value) -> Option<Self> {
        if task["botApi"] == true {
            return None;
        }
        Some(Self {
            bot_id: bot_id.to_owned(),
            thread: task["threadId"]
                .as_str()
                .expect("projected thread")
                .to_owned(),
        })
    }
}

pub(super) struct ResolvedSend {
    pub(super) thread: String,
    pub(super) send_id: Option<DesktopSendId>,
    pub(super) target: Option<TurnTarget>,
}

pub(super) fn resolve_send(
    workspace: &Workspace,
    bot_id: &str,
    body: &Send,
    peer: &FixturePeer,
) -> Result<ResolvedSend, Box<Response>> {
    let state = workspace.state.lock().expect("workspace lock");
    let Some(bot) = state.snapshot["bots"]
        .as_array()
        .expect("validated bots")
        .iter()
        .find(|bot| bot["id"] == bot_id)
    else {
        return Err(error(StatusCode::NOT_FOUND, "no such bot").into());
    };
    let current = bot["threadId"].as_str().expect("validated selected thread");
    let tasks = bot["tasks"].as_array().expect("validated task array");
    let companion = matches!(peer, FixturePeer::Companion);
    let thread = match body.thread_id.as_ref() {
        Some(Value::String(thread)) if is_task_id(thread) => thread,
        Some(_) => {
            return Err(error(StatusCode::BAD_REQUEST, "threadId must be a task id").into());
        }
        None => {
            if let Some(response) = unpinned_client_refusal(peer, tasks.len()) {
                return Err(response.into());
            }
            current
        }
    };
    let send_id = match parse_send_id(body.send_id.clone()) {
        Ok(key) => key,
        Err(()) => {
            return Err(error(
                StatusCode::BAD_REQUEST,
                "sendId must be a client-generated id",
            )
            .into());
        }
    };
    let Some(task) = tasks.iter().find(|task| task["threadId"] == thread) else {
        return Err(if companion {
            error(
                StatusCode::CONFLICT,
                "the bot switched tasks before it could receive the message",
            )
        } else {
            error(StatusCode::NOT_FOUND, "no such task")
        }
        .into());
    };
    Ok(ResolvedSend {
        thread: thread.to_owned(),
        send_id,
        target: TurnTarget::local(bot_id, task),
    })
}

pub(super) fn pause_refusal(
    workspace: &Workspace,
    lease: &WorkspaceLease,
    bot: &str,
) -> Option<Response> {
    match super::history::bot_turn_refusal(lease, bot) {
        Ok(None) => {}
        Ok(Some(message)) => {
            return Some((StatusCode::CONFLICT, Json(json!({ "error": message }))).into_response());
        }
        Err(_) => return Some(dispatch_unavailable()),
    }
    match hold_message(workspace, lease, bot) {
        Ok(Some(message)) => Some(
            (
                StatusCode::CONFLICT,
                Json(json!({ "error": message, "code": "bot_held" })),
            )
                .into_response(),
        ),
        Ok(None) => None,
        Err(_) => Some(error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Bot pause state could not be read",
        )),
    }
}

/// What a bot that tried to hand a paused bot work is told (pinned Node `botHolds.handoff`); none when it is not paused.
pub(super) fn handoff_hold_message(
    workspace: &Workspace,
    lease: &WorkspaceLease,
    id: &str,
) -> io::Result<Option<String>> {
    lease.ensure_current()?;
    let root = lease.open_root()?;
    let paused = super::provider_settings::paused_by_person(&root)
        .ok_or_else(|| io::Error::other("could not read bot pause state"))?;
    use super::provider_settings::HoldReason;
    let lookup = paused.lookup();
    let state = workspace.state.lock().expect("workspace lock");
    let Some(bot) = state.snapshot["bots"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|bot| bot["id"] == id)
    else {
        return Ok(None);
    };
    let Some(reason) = lookup.reason(bot) else {
        return Ok(None);
    };
    let name = bot["name"].as_str().unwrap_or(id);
    let by = match reason {
        HoldReason::All => " (every bot is paused)".to_owned(),
        HoldReason::Bot => String::new(),
        HoldReason::Department => format!(
            " (its {} department is paused)",
            omb_backend::js_data::trim(bot["section"].as_str().unwrap_or_default())
        ),
    };
    let resume = if matches!(reason, HoldReason::All) {
        "they can resume every bot from any bot's menu in the sidebar"
    } else {
        "they can resume it from its menu in the sidebar"
    };
    Ok(Some(format!(
        "@{name} is paused by the person{by}, so nothing was handed to it. Tell the person in one line that {resume}. Do not retry, and do not hand this to another bot to work around the pause."
    )))
}

pub(super) fn hold_message(
    workspace: &Workspace,
    lease: &WorkspaceLease,
    id: &str,
) -> io::Result<Option<String>> {
    lease.ensure_current()?;
    let root = lease.open_root()?;
    let paused = super::provider_settings::paused_by_person(&root)
        .ok_or_else(|| io::Error::other("could not read bot pause state"))?;
    use super::provider_settings::HoldReason;
    let lookup = paused.lookup();
    let state = workspace.state.lock().expect("workspace lock");
    let Some(bot) = state.snapshot["bots"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|bot| bot["id"] == id)
    else {
        return Ok(None);
    };
    let Some(reason) = lookup.reason(bot) else {
        return Ok(None);
    };
    let name = bot["name"].as_str().unwrap_or(id);
    let message = match reason {
        HoldReason::All => format!(
            "Every bot is paused, so {name} takes no new work. Resume every bot from any bot’s menu in the sidebar."
        ),
        HoldReason::Bot => format!(
            "{name} is paused, so it takes no new work. Resume it from its menu in the sidebar."
        ),
        HoldReason::Department => {
            let department =
                omb_backend::js_data::trim(bot["section"].as_str().unwrap_or_default());
            format!(
                "{name} is paused with the {department} department, so it takes no new work. Resume the department from its menu in the sidebar."
            )
        }
    };
    Ok(Some(message))
}

pub(super) async fn interrupt_body(request: Request, limit: usize) -> Result<Value, Box<Response>> {
    let bytes = axum::body::to_bytes(request.into_body(), limit)
        .await
        .map_err(|_| error(StatusCode::PAYLOAD_TOO_LARGE, "body too large"))?;
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    match omb_backend::json_input::from_slice(&bytes) {
        Ok(body @ (Value::Object(_) | Value::Null)) => Ok(body),
        Ok(_) => Err(error(StatusCode::BAD_REQUEST, "body must be a JSON object").into()),
        Err(_) => Err(error(StatusCode::BAD_REQUEST, "invalid JSON body").into()),
    }
}

pub(super) fn interrupt_selection(
    body: &Value,
) -> Result<(Option<String>, Option<String>), &'static str> {
    let body = match body {
        Value::Null => return Ok((None, None)),
        Value::Object(body) => body,
        _ => return Err("body must be a JSON object"),
    };
    let thread = match body.get("threadId") {
        None => None,
        Some(Value::String(thread)) if is_task_id(thread) => Some(thread.clone()),
        _ => return Err("threadId must be a task id"),
    };
    let turn = match body.get("turnId") {
        None => None,
        Some(Value::String(turn)) if !turn.is_empty() && turn.encode_utf16().count() <= 200 => {
            Some(turn.clone())
        }
        _ => return Err("turnId must name a turn"),
    };
    Ok((thread, turn))
}

pub(super) fn task_thread(stored: &Value, thread: Option<String>) -> Result<String, ()> {
    let current = stored["threadId"]
        .as_str()
        .expect("validated selected thread");
    let thread = thread.as_deref().unwrap_or(current);
    if !stored["tasks"]
        .as_array()
        .expect("validated task array")
        .iter()
        .any(|task| task["threadId"] == thread)
    {
        return Err(());
    }
    Ok(thread.to_owned())
}

fn error(status: StatusCode, text: &'static str) -> Response {
    (status, Json(json!({ "error": text }))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_body_holding_a_key_serde_json_reserves_is_refused() {
        let body = r#"{"$serde_json::private::RawValue":"{\"threadId\":\"t\"}"}"#;
        let request = Request::builder()
            .body(axum::body::Body::from(body))
            .unwrap();
        let refused = interrupt_body(request, 8192).await.unwrap_err();
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    }
}
