use super::*;
use crate::workspace::history::{RoomLine, RoomSteerClaim, Steered};
use tokio::{process::ChildStdin, sync::mpsc};

pub(in crate::workspace) struct SteerRequest {
    queue: String,
    response: oneshot::Sender<Response>,
}

pub(in crate::workspace) struct Steering {
    running: Arc<Running>,
    requests: mpsc::Receiver<SteerRequest>,
}

impl Steering {
    pub(super) fn new(running: Arc<Running>, requests: mpsc::Receiver<SteerRequest>) -> Self {
        Self { running, requests }
    }

    pub(in crate::workspace::fixture_turn) async fn next(&mut self) -> Option<SteerRequest> {
        self.requests.recv().await
    }

    pub(in crate::workspace::fixture_turn) async fn apply(
        &self,
        request: SteerRequest,
        input: &mut ChildStdin,
        deadline: Instant,
    ) -> live::SteerWrite {
        let running = self.running.clone();
        let queue = request.queue.clone();
        let claim = tokio::task::spawn_blocking(move || {
            let state = running
                .app
                .app
                .workspace
                .state
                .lock()
                .expect("workspace lock");
            History::claim_room_steer(
                &running.lease,
                &running.room,
                &running.turn.thread,
                &request.queue,
                |batch| {
                    let snapshot = &state.snapshot;
                    let group = snapshot["groups"]
                        .as_array()?
                        .iter()
                        .find(|group| group["id"] == running.room)?;
                    let bots = snapshot["bots"].as_array()?;
                    let mut leading = 0;
                    for (text, picks) in batch.lines() {
                        let named = mention::named_members(text, picks, group, bots).ok()?;
                        if !named.is_empty()
                            && !named
                                .iter()
                                .any(|member| member["id"] == running.turn.speaker["botId"])
                        {
                            break;
                        }
                        leading += 1;
                    }
                    Some(leading)
                },
            )
        })
        .await;
        let claim = match claim {
            Ok(Ok(RoomSteerClaim::Ready(claim))) => claim,
            refusal => {
                let response = match refusal {
                    Ok(Ok(RoomSteerClaim::NotHead(line))) => {
                        standing(&self.running.turn.thread, &queue, line)
                    }
                    Ok(Ok(RoomSteerClaim::Deferred)) => deferred(&self.running.turn.thread),
                    Ok(Ok(RoomSteerClaim::AddressedElsewhere)) => {
                        blocked(&self.running.turn.thread, "addressee")
                    }
                    _ => failed(),
                };
                let _ = request.response.send(response);
                return live::SteerWrite::NoFrame;
            }
        };
        let id = Uuid::new_v4();
        let (delivery, bytes) = match user_frame(&claim.prompt(), id) {
            Ok(frame) => (
                live::write_frame(input, &frame, deadline).await,
                frame.len(),
            ),
            Err(_) => (live::Delivery::Refused, 0),
        };
        let running = self.running.clone();
        let response = tokio::task::spawn_blocking(move || {
            let mut state = running
                .app
                .app
                .workspace
                .state
                .lock()
                .expect("workspace lock");
            let steered = match delivery {
                live::Delivery::Sent => Some(Steered::Confirmed),
                live::Delivery::Indeterminate => Some(Steered::Unconfirmed),
                live::Delivery::Refused => None,
            };
            let Ok(rows) =
                History::finish_room_steer(&running.lease, &running.turn.thread, claim, steered)
            else {
                return failed();
            };
            let Some(steered) = steered else {
                return deferred(&running.turn.thread);
            };
            let ids: Vec<_> = rows.iter().map(|row| row["queueId"].clone()).collect();
            let response = match steered {
                Steered::Confirmed => json!({
                    "ok": true, "steered": true, "threadId": running.turn.thread,
                    "messages": rows, "queueIds": ids,
                }),
                Steered::Unconfirmed => unconfirmed(&running.turn.thread, &rows, &ids),
            };
            for row in rows {
                running.message(&mut state, "message", row);
            }
            Json(response).into_response()
        })
        .await
        .unwrap_or_else(|_| failed());
        let _ = request.response.send(response);
        match delivery {
            live::Delivery::Sent => live::SteerWrite::Sent { id, bytes },
            live::Delivery::Refused | live::Delivery::Indeterminate => live::SteerWrite::CloseInput,
        }
    }
}

pub(in crate::workspace::fixture_turn) async fn steer(
    State(app): State<TurnRouter>,
    Path((room, queue)): Path<(String, String)>,
    request: Request,
) -> Response {
    if request.extensions().get::<CompanionQueue>().is_none()
        && let Err(refusal) = app
            .app
            .desktop
            .authorize_fixture_mutation(request.headers())
    {
        return crate::protocol::refusal_response(refusal);
    }
    let Ok(_permit) = app.pending.clone().try_acquire_owned() else {
        return busy();
    };
    let body = match interrupt_body(request, 1_000_000).await {
        Ok(body) => body,
        Err(refusal) => return *refusal,
    };
    let thread = body["threadId"].as_str();
    if thread.is_some_and(|thread| !is_task_id(thread)) {
        return error(StatusCode::BAD_REQUEST, "threadId must be a task id");
    }
    let (thread, sender) = {
        let state = app.app.workspace.state.lock().expect("workspace lock");
        let Some(group) = state.snapshot["groups"]
            .as_array()
            .expect("validated groups")
            .iter()
            .find(|group| group["id"] == room)
        else {
            return error(StatusCode::NOT_FOUND, "no such room");
        };
        let thread =
            thread.unwrap_or_else(|| group["threadId"].as_str().expect("validated thread ID"));
        if !group["tasks"]
            .as_array()
            .expect("validated room tasks")
            .iter()
            .any(|task| task["threadId"] == thread)
        {
            return error(
                StatusCode::CONFLICT,
                "the channel switched tasks before it could receive the message",
            );
        }
        let sender = app
            .room_control
            .lock()
            .expect("room control lock")
            .steer(&room, thread);
        (thread.to_owned(), sender)
    };
    if let Some(sender) = sender {
        let (response, answer) = oneshot::channel();
        match sender.try_send(SteerRequest {
            queue: queue.clone(),
            response,
        }) {
            Ok(()) => {
                if let Ok(answer) = answer.await {
                    return answer;
                }
            }
            Err(mpsc::error::TrySendError::Full(_)) => return busy(),
            Err(mpsc::error::TrySendError::Closed(_)) => (),
        }
    }
    tokio::task::spawn_blocking(
        move || match app.history.room_line(&room, &thread, &queue) {
            Ok(line) => standing(&thread, &queue, line),
            Err(_) => failed(),
        },
    )
    .await
    .unwrap_or_else(|_| failed())
}

fn standing(thread: &str, queue: &str, line: RoomLine) -> Response {
    match line {
        RoomLine::Head => deferred(thread),
        RoomLine::Steering => blocked(thread, "pending"),
        RoomLine::Ahead => blocked(thread, "ahead"),
        RoomLine::Interrupted => blocked(thread, "interrupted"),
        RoomLine::Unconfirmed(row) => {
            Json(unconfirmed(thread, &[row], &[json!(queue)])).into_response()
        }
        RoomLine::Delivered => Json(json!({ "ok": true, "threadId": thread })).into_response(),
        RoomLine::Missing => error(StatusCode::NOT_FOUND, "no such queued message"),
    }
}

fn unconfirmed(thread: &str, rows: &[Value], ids: &[Value]) -> Value {
    json!({
        "ok": true, "steered": false, "unconfirmed": true, "threadId": thread,
        "messages": rows, "queueIds": ids,
    })
}

fn blocked(thread: &str, by: &str) -> Response {
    Json(json!({ "ok": true, "queued": true, "threadId": thread, "blockedBy": by })).into_response()
}

fn deferred(thread: &str) -> Response {
    Json(json!({ "ok": true, "queued": true, "threadId": thread })).into_response()
}
