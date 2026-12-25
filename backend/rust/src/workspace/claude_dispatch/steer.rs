use super::RunningTurn;
use crate::desktop::FixturePeer;
use crate::workspace::{
    claude_turn::{Delivery, SteerWrite, user_frame, write_frame},
    history::{History, QueuedSend, SendReceipt, SteerClaim, SteeringBatch},
    turn_target::{accepted, dispatch_unavailable},
    turn_text::TurnText,
    writable::error,
};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use omb_backend::registry::note_bot_thread_asked;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

pub(in crate::workspace) enum SteerSource {
    Direct {
        text: TurnText,
        send_id: Option<String>,
    },
    Queued(String),
}

pub(in crate::workspace) struct SteerRequest {
    pub(super) source: SteerSource,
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
        let id = uuid::Uuid::new_v4();
        let bytes = std::sync::atomic::AtomicUsize::new(0);
        let delivered = self
            .deliver(request, async |prompt| match user_frame(&prompt, id) {
                Ok(frame) => {
                    bytes.store(frame.len(), std::sync::atomic::Ordering::Relaxed);
                    write_frame(input, &frame, deadline).await
                }
                Err(_) => Delivery::Refused,
            })
            .await;
        match delivered {
            None => SteerWrite::NoFrame,
            Some(Delivery::Sent) => SteerWrite::Sent {
                id,
                bytes: bytes.load(std::sync::atomic::Ordering::Relaxed),
            },
            Some(Delivery::Refused | Delivery::Indeterminate) => SteerWrite::CloseInput,
        }
    }

    /// Claims the request's text, hands the prompt to `send`, and answers the caller with what became of it; none
    /// when the claim was refused.
    pub(in crate::workspace) async fn deliver(
        &self,
        request: SteerRequest,
        send: impl AsyncFnOnce(String) -> Delivery,
    ) -> Option<Delivery> {
        let SteerRequest {
            source,
            peer,
            response,
        } = request;
        let turn = self.turn.clone();
        let claimed = {
            let turn = turn.clone();
            tokio::task::spawn_blocking(move || {
                let held = turn.conversations.writable.lease.blocking_lock();
                let (bot, thread) = (&turn.target.bot_id, &turn.target.thread);
                match source {
                    SteerSource::Direct { text, send_id } => {
                        match History::claim_direct_steering(
                            &held,
                            bot,
                            thread,
                            send_id.as_deref(),
                            &text,
                            peer,
                        ) {
                            Ok(Ok(batch)) => Ok(batch),
                            Ok(Err(receipt)) => Err(Box::new(replay(receipt, thread, &text))),
                            Err(_) => Err(Box::new(dispatch_unavailable())),
                        }
                    }
                    SteerSource::Queued(id) => {
                        match History::claim_steering(&held, bot, thread, &id, peer) {
                            Ok(SteerClaim::Claimed(batch)) => {
                                let workspace = &turn.conversations.app.workspace;
                                workspace.change_queue(thread, Vec::clear);
                                Ok(batch)
                            }
                            Ok(SteerClaim::Missing) => Err(Box::new(missing_queued())),
                            Ok(SteerClaim::Unsupported) => Err(Box::new(still_queued(thread))),
                            Err(_) => Err(Box::new(dispatch_unavailable())),
                        }
                    }
                }
            })
            .await
        };
        let batch = match claimed {
            Ok(Ok(batch)) => batch,
            Ok(Err(refusal)) => {
                let _ = response.send(*refusal);
                return None;
            }
            Err(_) => {
                let _ = response.send(dispatch_unavailable());
                return None;
            }
        };

        let prompt = batch.prompt();
        // Node's Codex takes no pictures into a running turn: the message waits, and says why.
        let pictures = turn.driver.get() == Some(&"codex") && {
            let lease = turn.conversations.writable.lease.lock().await;
            let store = lease.configured_directory().join("attachments");
            super::codex_images::extract(&prompt, &store)
                .map_or(true, |found| !found.images.is_empty())
        };
        let delivered = if pictures {
            Delivery::Refused
        } else {
            send(prompt).await
        };
        let persisted = tokio::task::spawn_blocking(move || {
            let held = turn.conversations.writable.lease.blocking_lock();
            let sent = delivered != Delivery::Refused;
            let thread = &turn.target.thread;
            let Ok(mut rows) = History::finish_steering(&held, thread, &batch, sent) else {
                return dispatch_unavailable();
            };
            let workspace = &turn.conversations.app.workspace;
            if !sent {
                let answer = match &batch {
                    SteeringBatch::Direct(item) => {
                        workspace.change_queue(thread, |items| items.push(item.chip()));
                        queued(thread, item)
                    }
                    SteeringBatch::Queued(_) => {
                        workspace.change_queue(thread, |items| {
                            items.splice(..0, batch.chips());
                        });
                        still_queued(thread)
                    }
                };
                return if pictures {
                    blocked_by_images(thread, &batch, answer)
                } else {
                    answer
                };
            }
            if let SteeringBatch::Queued(_) = batch
                && let Some(last) = rows.last()
                && let (Some(at), Some(text)) = (last["at"].as_u64(), last["text"].as_str())
                && let Err(cause) =
                    note_bot_thread_asked(&held, &turn.target.bot_id, thread, at, text)
            {
                eprintln!("Claude dispatch: could not record the question on the task: {cause}");
            }
            let mut state = workspace.state.lock().expect("workspace lock");
            for row in &rows {
                turn.message(&mut state, "message", row, row);
            }
            match batch {
                SteeringBatch::Direct(_) => {
                    accepted(thread, rows.pop().expect("one committed direct steer"))
                }
                SteeringBatch::Queued(_) => {
                    let ids: Vec<Value> = rows.iter().map(|row| row["queueId"].clone()).collect();
                    Json(json!({
                        "ok": true, "steered": true, "threadId": thread, "messages": rows, "queueIds": ids,
                    }))
                    .into_response()
                }
            }
        })
        .await;
        let _ = response.send(persisted.unwrap_or_else(|_| dispatch_unavailable()));
        Some(delivered)
    }
}

/// Node's `blockedBy: "images"` on the answer for a message that waits because of its pictures.
fn blocked_by_images(thread: &str, batch: &SteeringBatch, answer: Response) -> Response {
    let mut body = json!({"ok": true, "queued": true, "threadId": thread, "blockedBy": "images"});
    if let SteeringBatch::Direct(item) = batch {
        body["queueId"] = json!(item.id);
        body["at"] = json!(item.at);
    }
    (answer.status(), Json(body)).into_response()
}

pub(super) fn missing_queued() -> Response {
    error(StatusCode::NOT_FOUND, "no such queued message")
}

pub(super) fn still_queued(thread: &str) -> Response {
    Json(json!({ "ok": true, "queued": true, "threadId": thread })).into_response()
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
