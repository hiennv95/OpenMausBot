use super::*;
use std::collections::VecDeque;
use tokio::sync::watch;

const KEEP: Duration = Duration::from_secs(10 * 60);
const MAX_RECEIPTS: usize = 1000;

#[derive(Default)]
pub(in crate::workspace::fixture_turn) struct Control {
    active: Option<Active>,
    receipts: VecDeque<Receipt>,
}

struct Active {
    room: String,
    thread: String,
    cancel: Option<oneshot::Sender<()>>,
    lease: Arc<OwnedMutexGuard<WorkspaceLease>>,
    steer: Option<tokio::sync::mpsc::Sender<super::SteerRequest>>,
    settled: watch::Receiver<Option<bool>>,
}

struct Receipt {
    room: String,
    id: DesktopSendId,
    at: Instant,
    outcome: Outcome,
}

#[derive(Clone)]
enum Outcome {
    Switched,
    Idle,
    Stopping(watch::Receiver<Option<bool>>),
}

impl Control {
    pub(super) fn start(
        &mut self,
        room: &str,
        thread: &str,
        cancel: oneshot::Sender<()>,
        settled: watch::Receiver<Option<bool>>,
        lease: Arc<OwnedMutexGuard<WorkspaceLease>>,
        steer: Option<tokio::sync::mpsc::Sender<super::SteerRequest>>,
    ) {
        assert!(
            self.active.is_none(),
            "one room turn owns the fixture writer"
        );
        self.active = Some(Active {
            room: room.to_owned(),
            thread: thread.to_owned(),
            cancel: Some(cancel),
            settled,
            lease,
            steer,
        });
    }

    pub(super) fn writer(
        &self,
        room: &str,
        thread: Option<&str>,
    ) -> Option<Arc<OwnedMutexGuard<WorkspaceLease>>> {
        let active = self.active.as_ref()?;
        (active.room == room && thread.is_none_or(|thread| active.thread == thread))
            .then(|| active.lease.clone())
    }

    pub(super) fn steer(
        &self,
        room: &str,
        thread: &str,
    ) -> Option<tokio::sync::mpsc::Sender<super::SteerRequest>> {
        self.active
            .as_ref()
            .filter(|active| {
                active.room == room && active.thread == thread && active.cancel.is_some()
            })?
            .steer
            .clone()
    }

    pub(super) fn finish(&mut self) {
        self.active = None;
    }

    fn stop(&mut self, room: &Value, thread: Option<&str>, id: Option<DesktopSendId>) -> Outcome {
        let room_id = room["id"].as_str().expect("validated room ID");
        let now = Instant::now();
        if let Some(id) = &id {
            while self
                .receipts
                .front()
                .is_some_and(|receipt| now - receipt.at >= KEEP)
            {
                self.receipts.pop_front();
            }
            if let Some(receipt) = self
                .receipts
                .iter()
                .find(|receipt| receipt.room == room_id && receipt.id.as_str() == id.as_str())
            {
                return receipt.outcome.clone();
            }
        }
        let outcome = if thread.is_some_and(|thread| {
            !room["tasks"]
                .as_array()
                .expect("validated room tasks")
                .iter()
                .any(|task| task["threadId"] == thread)
        }) {
            Outcome::Switched
        } else if let Some(active) = self.active.as_mut().filter(|active| {
            active.room == room_id && thread.is_none_or(|thread| thread == active.thread)
        }) {
            if let Some(cancel) = active.cancel.take() {
                let _ = cancel.send(());
            }
            Outcome::Stopping(active.settled.clone())
        } else {
            Outcome::Idle
        };
        if let Some(id) = id {
            self.receipts.push_back(Receipt {
                room: room_id.to_owned(),
                id,
                at: now,
                outcome: outcome.clone(),
            });
            if self.receipts.len() > MAX_RECEIPTS {
                self.receipts.pop_front();
            }
        }
        outcome
    }
}

pub(in crate::workspace::fixture_turn) async fn interrupt(
    State(app): State<TurnRouter>,
    Path(room): Path<String>,
    request: Request,
) -> Response {
    if request.extensions().get::<CompanionStop>().is_none()
        && let Err(refusal) = app
            .app
            .desktop
            .authorize_fixture_mutation(request.headers())
    {
        return crate::protocol::refusal_response(refusal);
    }
    if !app
        .app
        .workspace
        .state
        .lock()
        .expect("workspace lock")
        .snapshot["groups"]
        .as_array()
        .expect("validated groups")
        .iter()
        .any(|group| group["id"] == room)
    {
        return error(StatusCode::NOT_FOUND, "no such room");
    }
    let body = match interrupt_body(request, 1_000_000).await {
        Ok(body) => body,
        Err(refusal) => return *refusal,
    };
    let thread = match body.get("threadId") {
        None => None,
        Some(Value::String(thread)) if is_task_id(thread) => Some(thread.as_str()),
        _ => return error(StatusCode::BAD_REQUEST, "threadId must be a task id"),
    };
    let Ok(id) = super::super::super::task_writes::parse_send_id(body.get("stopId").cloned())
    else {
        return error(
            StatusCode::BAD_REQUEST,
            "stopId must be a client-generated id",
        );
    };
    let outcome = {
        let state = app.app.workspace.state.lock().expect("workspace lock");
        let Some(group) = state.snapshot["groups"]
            .as_array()
            .expect("validated groups")
            .iter()
            .find(|group| group["id"] == room)
        else {
            return error(StatusCode::NOT_FOUND, "no such room");
        };
        app.room_control
            .lock()
            .expect("room control lock")
            .stop(group, thread, id)
    };
    match outcome {
        Outcome::Switched => error(
            StatusCode::CONFLICT,
            "the channel switched tasks before it could be interrupted",
        ),
        Outcome::Stopping(settled) => {
            if live::confirmed_stop(settled).await {
                Json(json!({ "ok": true })).into_response()
            } else {
                failed()
            }
        }
        Outcome::Idle => Json(json!({ "ok": true })).into_response(),
    }
}
