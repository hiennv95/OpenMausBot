use super::{Recorder, TurnRouter, change_queue, failed};
use crate::desktop::FixturePeer;
use crate::workspace::{
    fixture_turn::{PreparedSend, SendScope, error, send_receipt, user_frame},
    history::{History, SendReceipt, SteerClaim, SteeringBatch},
    projection::append_snapshot,
    turn_text::TurnText,
};
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;
use std::sync::Arc;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, timeout_at};

pub(in crate::workspace::fixture_turn) struct SteerRequest {
    source: SteerSource,
    peer: FixturePeer,
    response: oneshot::Sender<Response>,
}

enum SteerSource {
    Queue(String),
    Direct {
        text: TurnText,
        send_id: Option<String>,
    },
}

pub(in crate::workspace::fixture_turn) enum SteerWrite {
    NoFrame,
    Sent { id: uuid::Uuid, bytes: usize },
    CloseInput,
}

pub(in crate::workspace::fixture_turn) struct Steering {
    recorder: Arc<Recorder>,
    requests: mpsc::Receiver<SteerRequest>,
}

impl Steering {
    pub(super) fn new(recorder: Arc<Recorder>, requests: mpsc::Receiver<SteerRequest>) -> Self {
        Self { recorder, requests }
    }

    pub(in crate::workspace::fixture_turn) async fn next(&mut self) -> Option<SteerRequest> {
        self.requests.recv().await
    }

    pub(in crate::workspace::fixture_turn) async fn apply(
        &self,
        request: SteerRequest,
        input: &mut tokio::process::ChildStdin,
        deadline: Instant,
    ) -> SteerWrite {
        let recorder = self.recorder.clone();
        let peer = request.peer;
        let claimed = tokio::task::spawn_blocking(move || {
            let _active = recorder.app.live.active.lock().expect("live turn lock");
            let bot = &recorder.target.bot_id;
            let thread = &recorder.target.thread;
            let claim = match request.source {
                SteerSource::Queue(id) => {
                    match History::claim_steering(&recorder.lease, bot, thread, &id, peer) {
                        Ok(SteerClaim::Claimed(batch)) => {
                            change_queue(&recorder.app, thread, |items| items.clear());
                            Ok(batch)
                        }
                        Ok(SteerClaim::Missing) => Err(missing()),
                        Ok(SteerClaim::Unsupported) => Err(still_queued(thread)),
                        Err(_) => Err(failed()),
                    }
                }
                SteerSource::Direct { text, send_id } => {
                    match History::claim_direct_steering(
                        &recorder.lease,
                        bot,
                        thread,
                        send_id.as_deref(),
                        &text,
                        peer,
                    ) {
                        Ok(Ok(batch)) => Ok(batch),
                        Ok(Err(receipt)) => {
                            Err(
                                send_receipt(receipt, thread, &text.text, peer, SendScope::Bot)
                                    .unwrap_or_else(failed),
                            )
                        }
                        Err(_) => Err(failed()),
                    }
                }
            };
            (claim, request.response)
        })
        .await;
        let Ok((claim, response)) = claimed else {
            return SteerWrite::NoFrame;
        };
        let batch = match claim {
            Ok(batch) => batch,
            Err(refusal) => {
                let _ = response.send(refusal);
                return SteerWrite::NoFrame;
            }
        };

        let id = uuid::Uuid::new_v4();
        let (delivered, bytes) = match user_frame(&batch.prompt(), id) {
            Ok(frame) => (write_frame(input, &frame, deadline).await, frame.len()),
            Err(_) => (Delivery::Refused, 0),
        };
        let recorder = self.recorder.clone();
        let persisted = tokio::task::spawn_blocking(move || {
            let _active = recorder.app.live.active.lock().expect("live turn lock");
            let thread = &recorder.target.thread;
            let sent = delivered != Delivery::Refused;
            let Ok(rows) = History::finish_steering(&recorder.lease, thread, &batch, sent) else {
                return failed();
            };
            if !sent {
                return match batch {
                    SteeringBatch::Queued(_) => {
                        change_queue(&recorder.app, thread, |items| {
                            items.splice(..0, batch.chips());
                        });
                        still_queued(thread)
                    }
                    SteeringBatch::Direct(item) => {
                        let Ok(chips) = recorder.app.history.queued_chips(|owner, task| {
                            owner == recorder.target.bot_id && task == thread
                        }) else {
                            return failed();
                        };
                        change_queue(&recorder.app, thread, |items| {
                            *items = chips[thread].as_array().cloned().unwrap_or_default();
                        });
                        let text = item.text.text.clone();
                        send_receipt(
                            SendReceipt::Queued(item),
                            thread,
                            &text,
                            peer,
                            SendScope::Bot,
                        )
                        .unwrap_or_else(failed)
                    }
                };
            }
            let workspace = &recorder.app.app.workspace;
            let mut state = workspace.state.lock().expect("workspace lock");
            if let Some(bot) = recorder.selected_bot(&mut state) {
                for row in &rows {
                    append_snapshot(bot, row);
                }
            }
            for row in &rows {
                recorder.message(&mut state, "message", row.clone());
            }
            if let SteeringBatch::Direct(item) = batch {
                let mut rows = rows;
                let row = rows.pop().expect("one committed direct steer");
                return send_receipt(
                    SendReceipt::Accepted(row),
                    thread,
                    &item.text.text,
                    peer,
                    SendScope::Bot,
                )
                .unwrap_or_else(failed);
            }
            let ids: Vec<_> = rows.iter().map(|row| &row["queueId"]).collect();
            Json(json!({
                "ok": true, "steered": true, "threadId": thread, "messages": rows, "queueIds": ids,
            }))
            .into_response()
        })
        .await;
        let _ = response.send(persisted.unwrap_or_else(|_| failed()));
        match delivered {
            Delivery::Sent => SteerWrite::Sent { id, bytes },
            Delivery::Refused | Delivery::Indeterminate => SteerWrite::CloseInput,
        }
    }
}

pub(in crate::workspace::fixture_turn) async fn steer(
    app: &TurnRouter,
    bot: &str,
    thread: &str,
    queue_id: &str,
    peer: FixturePeer,
) -> Response {
    if let Some(result) = send_to_turn(
        app,
        bot,
        thread,
        SteerSource::Queue(queue_id.to_owned()),
        peer,
    )
    .await
    {
        return result;
    }
    let state = app.app.workspace.state.lock().expect("workspace lock");
    let pending = state.snapshot["botQueuedMessages"][thread]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item["queueId"] == queue_id));
    if pending {
        still_queued(thread)
    } else {
        missing()
    }
}

pub(in crate::workspace::fixture_turn) async fn steer_direct(
    app: &TurnRouter,
    target: &PreparedSend,
    peer: FixturePeer,
) -> Option<Response> {
    send_to_turn(
        app,
        &target.target.bot_id,
        &target.target.thread,
        SteerSource::Direct {
            text: target.text.clone(),
            send_id: target.send_id.as_ref().map(|id| id.as_str().to_owned()),
        },
        peer,
    )
    .await
}

async fn send_to_turn(
    app: &TurnRouter,
    bot: &str,
    thread: &str,
    source: SteerSource,
    peer: FixturePeer,
) -> Option<Response> {
    let sender = {
        let active = app.live.active.lock().expect("live turn lock");
        active
            .as_ref()
            .filter(|turn| turn.bot == bot && turn.thread == thread && turn.cancel.is_some())
            .map(|turn| turn.steer.clone())
    }?;
    let (response, result) = oneshot::channel();
    sender
        .send(SteerRequest {
            source,
            peer,
            response,
        })
        .await
        .ok()?;
    result.await.ok()
}

fn missing() -> Response {
    error(StatusCode::NOT_FOUND, "no such queued message")
}

fn still_queued(thread: &str) -> Response {
    Json(json!({ "ok": true, "queued": true, "threadId": thread })).into_response()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace::fixture_turn) enum Delivery {
    Refused,
    Sent,
    Indeterminate,
}

pub(in crate::workspace::fixture_turn) async fn write_frame(
    input: &mut (impl AsyncWrite + Unpin),
    frame: &[u8],
    deadline: Instant,
) -> Delivery {
    let mut sent = 0;
    while sent < frame.len() {
        match timeout_at(deadline, input.write(&frame[sent..])).await {
            Ok(Ok(n)) if n != 0 => sent += n,
            _ if sent == 0 => return Delivery::Refused,
            _ => return Delivery::Indeterminate,
        }
    }
    Delivery::Sent
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn a_partial_frame_is_uncertain_and_a_closed_pipe_refuses() {
        let (mut writer, reader) = tokio::io::duplex(2);
        let limit = Instant::now() + Duration::from_millis(50);
        assert_eq!(
            write_frame(&mut writer, b"hello\n", limit).await,
            Delivery::Indeterminate
        );
        drop(reader);
        assert_eq!(
            write_frame(
                &mut writer,
                b"hello\n",
                Instant::now() + Duration::from_secs(1)
            )
            .await,
            Delivery::Refused,
        );
    }
}
