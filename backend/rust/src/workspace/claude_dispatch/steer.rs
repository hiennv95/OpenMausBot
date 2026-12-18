use super::RunningTurn;
use crate::desktop::FixturePeer;
use crate::workspace::{
    claude_turn::{Delivery, SteerWrite, user_frame, write_frame},
    history::{History, QueuedSend, SendReceipt, SteeringBatch},
    turn_target::{accepted, dispatch_unavailable},
    turn_text::TurnText,
    writable::error,
};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

pub(in crate::workspace) struct SteerRequest {
    pub(super) text: TurnText,
    pub(super) send_id: Option<String>,
    pub(super) peer: FixturePeer,
    pub(super) response: oneshot::Sender<Response>,
}

pub(in crate::workspace) struct Steering {
    turn: Arc<RunningTurn>,
    requests: mpsc::Receiver<SteerRequest>,
}

impl Steering {
    pub(super) fn new(turn: Arc<RunningTurn>, requests: mpsc::Receiver<SteerRequest>) -> Self {
        Self { turn, requests }
    }

    pub(in crate::workspace) async fn next(&mut self) -> Option<SteerRequest> {
        self.requests.recv().await
    }

    pub(in crate::workspace) async fn apply(
        &self,
        request: SteerRequest,
        input: &mut tokio::process::ChildStdin,
        deadline: Instant,
    ) -> SteerWrite {
        let SteerRequest {
            text,
            send_id,
            peer,
            response,
        } = request;
        let turn = self.turn.clone();
        let claimed = {
            let turn = turn.clone();
            let text = text.clone();
            tokio::task::spawn_blocking(move || {
                let held = turn.conversations.writable.lease.blocking_lock();
                History::claim_direct_steering(
                    &held,
                    &turn.target.bot_id,
                    &turn.target.thread,
                    send_id.as_deref(),
                    &text,
                    peer,
                )
            })
            .await
        };
        let batch = match claimed {
            Ok(Ok(Ok(batch))) => batch,
            Ok(Ok(Err(receipt))) => {
                let _ = response.send(replay(receipt, &turn.target.thread, &text));
                return SteerWrite::NoFrame;
            }
            _ => {
                let _ = response.send(dispatch_unavailable());
                return SteerWrite::NoFrame;
            }
        };

        let id = uuid::Uuid::new_v4();
        let (delivered, bytes) = match user_frame(&batch.prompt(), id) {
            Ok(frame) => (write_frame(input, &frame, deadline).await, frame.len()),
            Err(_) => (Delivery::Refused, 0),
        };
        let persisted = tokio::task::spawn_blocking(move || {
            let held = turn.conversations.writable.lease.blocking_lock();
            let sent = delivered != Delivery::Refused;
            let thread = &turn.target.thread;
            let Ok(mut rows) = History::finish_steering(&held, thread, &batch, sent) else {
                return dispatch_unavailable();
            };
            if !sent {
                let SteeringBatch::Direct(item) = &batch else {
                    unreachable!("a direct steer claims one item");
                };
                return queued(thread, item);
            }
            let row = rows.pop().expect("one committed direct steer");
            let mut state = turn
                .conversations
                .app
                .workspace
                .state
                .lock()
                .expect("workspace lock");
            turn.message(&mut state, "message", &row, &row);
            accepted(thread, row)
        })
        .await;
        let _ = response.send(persisted.unwrap_or_else(|_| dispatch_unavailable()));
        match delivered {
            Delivery::Sent => SteerWrite::Sent { id, bytes },
            Delivery::Refused | Delivery::Indeterminate => SteerWrite::CloseInput,
        }
    }
}

pub(super) fn queued(thread: &str, item: &QueuedSend) -> Response {
    (
        StatusCode::ACCEPTED,
        Json(json!({
            "ok": true, "queued": true, "queueId": item.id, "threadId": thread, "at": item.at,
        })),
    )
        .into_response()
}

pub(in crate::workspace) fn replay(
    receipt: SendReceipt,
    thread: &str,
    text: &TurnText,
) -> Response {
    match receipt {
        SendReceipt::Accepted(row) if text.matches_receipt(&row) => accepted(thread, row),
        SendReceipt::Accepted(_) => error(
            StatusCode::CONFLICT,
            "sendId already belongs to another message",
        ),
        SendReceipt::Queued(item) => queued(thread, &item),
        SendReceipt::Cancelled => error(
            StatusCode::CONFLICT,
            "this queued sendId was cancelled; send a new message to try again",
        ),
        _ => dispatch_unavailable(),
    }
}
