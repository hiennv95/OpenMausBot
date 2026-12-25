use crate::workspace::task_writes::{publish_selected_branch, publish_suggested_link};
use crate::workspace::writable::publish_thread_activity_read_state;
use omb_backend::registry::BotReadChange;
use omb_backend::thread_link::{ThreadLink, last_change_request};
mod approval;
mod steering;

use super::{
    EngineEnd, EngineText, FollowUp, History, PreparedSend, SendReceipt, TurnRouter, TurnTarget,
    cancel_followup, change_queue, failed, hold_message, send_receipt,
};
use crate::desktop::FixturePeer;
use crate::workspace::history::{StartedTurn, StoredReceipt, TurnStart};
use crate::workspace::{OrderedState, history::LiveOutcome, projection::append_snapshot};
pub(super) use approval::{Decision, respond, respond_in_thread};
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::io;
use std::sync::{Arc, Mutex, Weak};
pub(in crate::workspace) use steering::SteerWrite;
pub(super) use steering::{Delivery, SteerRequest, Steering, steer, steer_direct, write_frame};
use tokio::sync::{Notify, OwnedMutexGuard, mpsc, oneshot, watch};

#[derive(Default)]
pub(in crate::workspace) struct Slot {
    active: Mutex<Option<Active>>,
    writer: Mutex<Weak<OwnedMutexGuard<WorkspaceLease>>>,
    batch_read_writer: Mutex<Weak<OwnedMutexGuard<WorkspaceLease>>>,
    pub(super) accepted: Notify,
    preparing: Mutex<Option<String>>,
}

struct Active {
    thread: String,
    bot: String,
    lease: Arc<OwnedMutexGuard<WorkspaceLease>>,
    turn: String,
    cancel: Option<oneshot::Sender<()>>,
    steer: mpsc::Sender<SteerRequest>,
    settled: watch::Receiver<Option<bool>>,
    approval: Option<approval::Pending>,
}

impl Slot {
    pub(in crate::workspace) fn with_read_mark_lease<T>(
        &self,
        lease: &tokio::sync::Mutex<WorkspaceLease>,
        mark: impl FnOnce(&WorkspaceLease) -> T,
    ) -> Option<T> {
        let writer = self
            .batch_read_writer
            .lock()
            .expect("batch read writer lock")
            .upgrade();
        if let Some(lease) = writer {
            return Some(mark(&lease));
        }
        self.with_write_lease(lease, mark)
    }

    pub(super) fn share_batch_read_writer(&self, lease: &Arc<OwnedMutexGuard<WorkspaceLease>>) {
        *self
            .batch_read_writer
            .lock()
            .expect("batch read writer lock") = Arc::downgrade(lease);
    }

    pub(in crate::workspace) fn with_write_lease<T>(
        &self,
        lease: &tokio::sync::Mutex<WorkspaceLease>,
        select: impl FnOnce(&WorkspaceLease) -> T,
    ) -> Option<T> {
        let writer = self.writer.lock().expect("live writer lock").upgrade();
        if let Some(lease) = writer {
            return Some(select(&lease));
        }
        let lease = lease.try_lock().ok()?;
        Some(select(&lease))
    }

    fn share_writer(&self, lease: &Arc<OwnedMutexGuard<WorkspaceLease>>) {
        *self.writer.lock().expect("live writer lock") = Arc::downgrade(lease);
    }

    fn prepare(
        &self,
        lease: &Arc<OwnedMutexGuard<WorkspaceLease>>,
        thread: &str,
    ) -> Preparation<'_> {
        let mut starting = self.preparing.lock().expect("turn preparation lock");
        assert!(
            starting.is_none(),
            "one turn can prepare under the workspace lease"
        );
        *starting = Some(thread.to_owned());
        self.share_writer(lease);
        Preparation(self)
    }

    pub(in crate::workspace) fn unless_preparing<T>(
        &self,
        thread: &str,
        run: impl FnOnce() -> T,
    ) -> Option<T> {
        let starting = self.preparing.lock().expect("turn preparation lock");
        (starting.as_deref() != Some(thread)).then(run)
    }

    pub(super) fn stop(
        &self,
        bot: &str,
        thread: &str,
        target: Option<&str>,
    ) -> Option<watch::Receiver<Option<bool>>> {
        let mut slot = self.active.lock().expect("live turn lock");
        let active = slot.as_mut()?;
        if active.bot != bot
            || active.thread != thread
            || target.is_some_and(|id| active.turn != id)
        {
            return None;
        }
        Some(active.interrupt())
    }
}

struct Preparation<'a>(&'a Slot);

impl Drop for Preparation<'_> {
    fn drop(&mut self) {
        self.0
            .preparing
            .lock()
            .expect("turn preparation lock")
            .take();
    }
}

impl Active {
    fn interrupt(&mut self) -> watch::Receiver<Option<bool>> {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
        self.settled.clone()
    }
}

pub(super) async fn confirmed_stop(mut settled: watch::Receiver<Option<bool>>) -> bool {
    settled
        .wait_for(Option::is_some)
        .await
        .is_ok_and(|result| *result == Some(true))
}

pub(super) async fn enqueue(
    app: TurnRouter,
    target: PreparedSend,
    follow_up: FollowUp,
    peer: FixturePeer,
) -> Option<Response> {
    match tokio::task::spawn_blocking(move || enqueue_active(&app, &target, follow_up, peer)).await
    {
        Ok(Some((receipt, stopped))) => {
            if let Some(stopped) = stopped
                && !confirmed_stop(stopped).await
            {
                return Some(failed());
            }
            Some(receipt)
        }
        Ok(None) => None,
        Err(_) => Some(failed()),
    }
}

fn enqueue_active(
    app: &TurnRouter,
    request: &PreparedSend,
    follow_up: FollowUp,
    peer: FixturePeer,
) -> Option<(Response, Option<watch::Receiver<Option<bool>>>)> {
    let target = &request.target;
    let mut active = app.live.active.lock().expect("live turn lock");
    let turn = active.as_mut()?;
    if turn.thread != target.thread || turn.bot != target.bot_id {
        return None;
    }
    let Ok((receipt, created)) = History::enqueue(
        &turn.lease,
        &target.bot_id,
        &target.thread,
        request.send_id.as_ref().map(|id| id.as_str()),
        &request.text,
        peer,
    ) else {
        return Some((failed(), None));
    };
    if let SendReceipt::Queued(queued) = &receipt
        && created
    {
        change_queue(app, &target.thread, |items| {
            items.push(queued.chip());
        });
    }
    let stopped = (created && matches!(follow_up, FollowUp::Restart)).then(|| turn.interrupt());
    let response = send_receipt(
        receipt,
        &target.thread,
        &request.text.text,
        peer,
        super::SendScope::Bot,
    )?;
    Some((response, stopped))
}

pub(super) fn cancel(
    app: &TurnRouter,
    bot: &str,
    thread: &str,
    queue: &str,
    peer: FixturePeer,
) -> Option<Response> {
    let active = app.live.active.lock().expect("live turn lock");
    let turn = active.as_ref()?;
    Some(cancel_followup(app, &turn.lease, bot, thread, queue, peer))
}

impl TurnTarget {
    fn set_activity(&self, state: &mut OrderedState, started_at: Option<&Value>) {
        let bot = state.snapshot["bots"]
            .as_array_mut()
            .expect("projected bots")
            .iter_mut()
            .find(|bot| bot["id"] == self.bot_id)
            .expect("turn bot");
        let busy = started_at.is_some();
        let activity = if busy { "working" } else { "idle" };
        bot["busy"] = json!(busy);
        bot["activity"] = json!(activity);
        let task = bot["tasks"]
            .as_array_mut()
            .expect("projected tasks")
            .iter_mut()
            .find(|task| task["threadId"] == self.thread)
            .expect("turn task");
        task["busy"] = json!(busy);
        task["activity"] = json!(activity);
        if let Some(at) = started_at {
            task["turnStartedAt"] = at.clone();
        } else {
            task.as_object_mut()
                .expect("projected task")
                .remove("turnStartedAt");
        }
    }
}

pub(super) fn start_restored(app: &TurnRouter) -> io::Result<()> {
    if !app.engine.is_live() {
        return Ok(());
    }
    let targets = {
        let state = app.app.workspace.state.lock().expect("workspace lock");
        let queues = state.snapshot["botQueuedMessages"]
            .as_object()
            .expect("projected queues");
        let mut targets = Vec::new();
        for bot in state.snapshot["bots"].as_array().expect("projected bots") {
            for task in bot["tasks"].as_array().expect("projected tasks") {
                let thread = task["threadId"].as_str().expect("projected thread");
                if queues.contains_key(thread)
                    && let Some(target) =
                        TurnTarget::local(bot["id"].as_str().expect("projected bot"), task)
                {
                    targets.push(target);
                }
            }
        }
        targets
    };
    if !targets.is_empty() {
        let lease = app
            .lease
            .clone()
            .try_lock_owned()
            .map_err(io::Error::other)?;
        let app = app.clone();
        tokio::spawn(async move {
            let lease = Arc::new(lease);
            for target in targets {
                if !drain(&app, &lease, &Arc::new(target)).await {
                    break;
                }
            }
        });
    }
    Ok(())
}

pub(super) async fn run(
    app: TurnRouter,
    lease: OwnedMutexGuard<WorkspaceLease>,
    request: PreparedSend,
    receipt: &mut Option<oneshot::Sender<Response>>,
) -> Response {
    let lease = Arc::new(lease);
    let target = Arc::new(request.target);
    let preparation = app.live.prepare(&lease, &target.thread);
    let edited = request.edit.is_some();
    let (store, destination) = (lease.clone(), target.clone());
    let Ok(Ok(start)) = tokio::task::spawn_blocking(move || {
        let send_id = request.send_id.as_ref().map(|id| id.as_str());
        let start = match request.edit {
            Some(source) => History::start_edit(
                &store,
                &destination.bot_id,
                &destination.thread,
                source,
                &request.text,
                send_id,
            )
            .map(|(user, at)| TurnStart::Started(user, at)),
            None => History::start_bot_turn(
                &store,
                &destination.bot_id,
                &destination.thread,
                &request.text,
                send_id,
            ),
        }?;
        let (user, created_at) = match start {
            TurnStart::Started(user, at) => (user, at),
            existing => return Ok(Err(existing)),
        };
        Ok::<_, io::Error>(Ok(StartedTurn {
            rows: vec![user],
            prompt: request.text.prompt().into_owned(),
            created_at,
        }))
    })
    .await
    else {
        return failed();
    };
    let start = match start {
        Ok(start) => start,
        Err(TurnStart::Existing(StoredReceipt::Accepted(row))) => {
            let mut response = json!({"ok": true, "threadId": target.thread, "message": row});
            if row["steered"] == true {
                response["steered"] = json!(true);
            }
            return (StatusCode::ACCEPTED, Json(response)).into_response();
        }
        Err(TurnStart::Existing(StoredReceipt::Cancelled)) => {
            return super::error(
                StatusCode::CONFLICT,
                "this queued sendId was cancelled; send a new message to try again",
            );
        }
        Err(TurnStart::ConflictingPayload) => {
            return super::error(
                StatusCode::CONFLICT,
                "sendId already belongs to another message",
            );
        }
        Err(_) => {
            return super::error(StatusCode::CONFLICT, "queue receipt requires Node");
        }
    };
    if run_one(
        app.clone(),
        lease.clone(),
        target.clone(),
        start,
        receipt,
        preparation,
        edited,
    )
    .await
        && drain(&app, &lease, &target).await
    {
        StatusCode::OK.into_response()
    } else {
        failed()
    }
}

async fn drain(
    app: &TurnRouter,
    lease: &Arc<OwnedMutexGuard<WorkspaceLease>>,
    target: &Arc<TurnTarget>,
) -> bool {
    while !app.app.stopping.has_changed().unwrap_or(true) {
        let Ok(refusal) = hold_message(&app.app.workspace, lease, &target.bot_id) else {
            return false;
        };
        let held = refusal.is_some();
        let preparation = app.live.prepare(lease, &target.thread);
        let (store, next) = (lease.clone(), target.clone());
        let start = match tokio::task::spawn_blocking(move || {
            History::start_queued_turn(&store, &next.bot_id, &next.thread, refusal.as_deref())
        })
        .await
        {
            Ok(Ok(Some(start))) => start,
            Ok(Ok(None)) => return true,
            _ => return false,
        };
        if held {
            drop(preparation);
            change_queue(app, &target.thread, |items| {
                items.retain(|item| {
                    !start
                        .rows
                        .iter()
                        .any(|row| row.get("queueId").is_some_and(|id| id == &item["queueId"]))
                });
            });
            let workspace = &app.app.workspace;
            let mut state = workspace.state.lock().expect("workspace lock");
            if let Some(bot) = super::selected_bot(&mut state, &target.bot_id, &target.thread) {
                for row in &start.rows {
                    append_snapshot(bot, row);
                }
            }
            for row in start.rows {
                workspace.publish_frame(
                    &mut state,
                    "message",
                    json!({ "threadId": target.thread, "message": row }),
                );
            }
            continue;
        }
        if !run_one(
            app.clone(),
            lease.clone(),
            target.clone(),
            start,
            &mut None,
            preparation,
            false,
        )
        .await
        {
            return false;
        }
    }
    true
}

async fn run_one(
    app: TurnRouter,
    lease: Arc<OwnedMutexGuard<WorkspaceLease>>,
    target: Arc<TurnTarget>,
    start: StartedTurn,
    receipt: &mut Option<oneshot::Sender<Response>>,
    preparation: Preparation<'_>,
    edited: bool,
) -> bool {
    let StartedTurn {
        rows,
        prompt,
        created_at,
    } = start;
    let user = rows.last().expect("started turn request").clone();
    let queue_ids: Vec<String> = rows
        .iter()
        .filter_map(|row| row["queueId"].as_str().map(str::to_owned))
        .collect();
    if !queue_ids.is_empty() {
        change_queue(&app, &target.thread, |items| {
            items.retain(|item| !queue_ids.iter().any(|id| item["queueId"] == id.as_str()));
        });
    }
    let turn = uuid::Uuid::new_v4().to_string();
    let (cancel, stopped) = oneshot::channel();
    let (settle, settled) = watch::channel(None);
    let (steer, requests) = mpsc::channel(1);
    let active = Active {
        thread: target.thread.clone(),
        bot: target.bot_id.clone(),
        lease: lease.clone(),
        turn: turn.clone(),
        cancel: Some(cancel),
        steer,
        settled,
        approval: None,
    };
    let mut accepted = user.clone();
    accepted
        .as_object_mut()
        .expect("user row")
        .remove("requestPending");

    let (owner, current, workspace) = (lease.clone(), target.clone(), app.app.workspace.clone());
    let _ = tokio::task::spawn_blocking(move || {
        let mut state = workspace.state.lock().expect("workspace lock");
        publish_thread_activity_read_state(
            &workspace,
            &mut state,
            &owner,
            &current.bot_id,
            &current.thread,
            BotReadChange::TurnStarted,
            None,
        );
    })
    .await;
    {
        let mut running = app.live.active.lock().expect("live turn lock");
        assert!(
            running.is_none(),
            "the workspace lease owns one live fixture turn"
        );
        *running = Some(active);
        let workspace = &app.app.workspace;
        let mut state = workspace.state.lock().expect("workspace lock");
        target.set_activity(&mut state, Some(&user["at"]));
        drop(preparation);
        if let Some(bot) = super::selected_bot(&mut state, &target.bot_id, &target.thread) {
            for row in &rows {
                append_snapshot(bot, row);
            }
        }
        for row in &rows[..rows.len() - 1] {
            workspace.publish_frame(
                &mut state,
                "message",
                json!({ "threadId": target.thread, "message": row }),
            );
        }
        workspace.publish_frame(
            &mut state,
            "message",
            json!({ "threadId": target.thread, "message": accepted }),
        );
        if edited {
            publish_selected_branch(
                workspace,
                &mut state,
                &target.bot_id,
                &target.thread,
                accepted["id"].as_str().expect("accepted edit ID"),
            );
        }
        workspace.publish_frame(
            &mut state,
            "runtime",
            json!({ "event": {
                "eventId": uuid::Uuid::new_v4().to_string(), "createdAt": created_at,
                "type": "turn.started", "provider": "claudeAgent", "providerInstanceId": "claude",
                "engineStart": "cold", "threadId": target.thread, "turnId": turn,
            }}),
        );
    }
    app.live.accepted.notify_waiters();
    if let Some(receipt) = receipt.take() {
        let _ = receipt.send(
            (
                StatusCode::ACCEPTED,
                Json(if edited {
                    json!({ "ok": true, "message": accepted })
                } else {
                    json!({ "ok": true, "threadId": target.thread, "message": accepted })
                }),
            )
                .into_response(),
        );
    }
    let recorder = Arc::new(Recorder {
        app,
        lease,
        target,
        turn,
        created_at,
        user_id: user["id"].as_str().expect("accepted request ID").to_owned(),
        suggested_link: Mutex::new(None),
    });
    let result = recorder
        .app
        .engine
        .read_reply(
            recorder.lease.directory(),
            &prompt,
            Some(super::EngineSteering::Bot(Steering::new(
                recorder.clone(),
                requests,
            ))),
            Some(&recorder),
            async {
                let _ = stopped.await;
            },
            |event| recorder.clone().observe(event),
        )
        .await;
    let outcome = match result {
        Ok(EngineEnd::Stopped(_)) => Some(LiveOutcome::Stopped),
        Ok(EngineEnd::Completed(completion)) => Some(LiveOutcome::Answered(completion)),
        Err(_) => None,
    };
    recorder
        .app
        .live
        .active
        .lock()
        .expect("live turn lock")
        .take();
    let finished = tokio::task::spawn_blocking(move || recorder.finish(user, outcome, &queue_ids))
        .await
        .unwrap_or(false);
    settle.send_replace(Some(finished));
    finished
}

pub(in crate::workspace) struct Recorder {
    app: TurnRouter,
    lease: Arc<OwnedMutexGuard<WorkspaceLease>>,
    target: Arc<TurnTarget>,
    turn: String,
    created_at: String,
    user_id: String,
    suggested_link: Mutex<Option<ThreadLink>>,
}

impl Recorder {
    async fn observe(self: Arc<Self>, text: EngineText) -> io::Result<()> {
        let (event, row) = match text {
            EngineText::Delta(delta) => (
                json!({ "type": "content.delta", "streamKind": "assistant_text", "delta": delta }),
                None,
            ),
            EngineText::Committed(text) => {
                let recorder = self.clone();
                let row = tokio::task::spawn_blocking(move || {
                    let workspace = &recorder.app.app.workspace;
                    let mut state = workspace.state.lock().expect("workspace lock");
                    let row = History::append_live_answer(
                        &recorder.lease,
                        &recorder.target.thread,
                        &recorder.turn,
                        &recorder.user_id,
                        &text,
                    )?;
                    publish_thread_activity_read_state(
                        workspace,
                        &mut state,
                        &recorder.lease,
                        &recorder.target.bot_id,
                        &recorder.target.thread,
                        BotReadChange::ReleaseHold,
                        None,
                    );
                    Ok::<_, io::Error>(row)
                })
                .await
                .map_err(io::Error::other)??;
                if let Some(url) = row["text"].as_str().and_then(last_change_request) {
                    *self
                        .suggested_link
                        .lock()
                        .expect("change request link lock") = ThreadLink::parse(url);
                }
                (
                    json!({ "type": "item.completed", "itemType": "assistant_text", "text": row["text"] }),
                    Some(row),
                )
            }
        };
        let workspace = &self.app.app.workspace;
        let mut state = workspace.state.lock().expect("workspace lock");
        if let Some(row) = row {
            if let Some(bot) = self.selected_bot(&mut state) {
                append_snapshot(bot, &row);
            }
            self.message(&mut state, "message", row);
        }
        self.runtime(&mut state, &self.created_at, event);
        Ok(())
    }

    fn finish(&self, user: Value, outcome: Option<LiveOutcome>, queue_ids: &[String]) -> bool {
        let saved = outcome.as_ref().and_then(|outcome| {
            History::settle_turn(
                &self.lease,
                &self.target.thread,
                &self.target.bot_id,
                &self.turn,
                user,
                outcome,
                queue_ids,
            )
            .ok()
        });
        let workspace = &self.app.app.workspace;
        let mut state = workspace.state.lock().expect("workspace lock");
        self.target.set_activity(&mut state, None);
        if let Some(bot) = self.selected_bot(&mut state)
            && let Some(saved) = &saved
        {
            let messages = bot["messages"].as_array_mut().expect("validated messages");
            for row in std::iter::once(&saved.user).chain(&saved.terminal) {
                if let Some(stored) = messages.iter_mut().find(|entry| entry["id"] == row["id"]) {
                    *stored = row.clone();
                }
            }
            for row in saved.stopped.iter().chain(std::iter::once(&saved.digest)) {
                append_snapshot(bot, row);
            }
        }
        let Some(saved) = saved else {
            publish_thread_activity_read_state(
                workspace,
                &mut state,
                &self.lease,
                &self.target.bot_id,
                &self.target.thread,
                BotReadChange::ActivityEnded,
                None,
            );
            return false;
        };
        publish_thread_activity_read_state(
            workspace,
            &mut state,
            &self.lease,
            &self.target.bot_id,
            &self.target.thread,
            BotReadChange::ReplyFinished,
            None,
        );
        if matches!(outcome, Some(LiveOutcome::Answered(_)))
            && let Some(link) = self
                .suggested_link
                .lock()
                .expect("change request link lock")
                .take()
        {
            publish_suggested_link(
                workspace,
                &mut state,
                &self.lease,
                &self.target.bot_id,
                &self.target.thread,
                &link,
            );
        }
        self.message(&mut state, "message.patch", saved.user);
        if let Some(terminal) = saved.terminal {
            self.message(&mut state, "message.patch", terminal);
        }
        if let Some(stopped) = saved.stopped {
            self.message(&mut state, "message", stopped);
        }
        let completion = outcome.as_ref().and_then(|outcome| match outcome {
            LiveOutcome::Answered(completion) => Some(completion),
            LiveOutcome::Stopped | LiveOutcome::Interrupted(_) | LiveOutcome::Cut => None,
        });
        let mut event = json!({
            "type": "turn.completed", "ok": completion.is_some(),
            "stopReason": if completion.is_some() { "end_turn" } else { "interrupted" },
            "cost": completion.and_then(|completion| completion.cost),
        });
        if let Some(usage) = completion.and_then(|completion| completion.usage.as_ref()) {
            event["usage"] = json!(usage);
        }
        self.runtime(&mut state, &saved.created_at, event);
        self.message(&mut state, "message", saved.digest);
        true
    }

    fn selected_bot<'a>(&self, state: &'a mut OrderedState) -> Option<&'a mut Value> {
        super::selected_bot(state, &self.target.bot_id, &self.target.thread)
    }

    fn message(&self, state: &mut OrderedState, kind: &str, row: Value) {
        self.app.app.workspace.publish_frame(
            state,
            kind,
            json!({ "threadId": self.target.thread, "message": row }),
        );
    }

    fn runtime(&self, state: &mut OrderedState, created_at: &str, mut event: Value) {
        event["eventId"] = json!(uuid::Uuid::new_v4().to_string());
        event["createdAt"] = json!(created_at);
        event["provider"] = json!("claudeAgent");
        event["providerInstanceId"] = json!("claude");
        event["threadId"] = json!(self.target.thread);
        event["turnId"] = json!(self.turn);
        self.app
            .app
            .workspace
            .publish_frame(state, "runtime", json!({ "event": event }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_can_share_a_finishing_turn_writer_until_it_releases_the_lease() {
        let root = tempfile::tempdir().unwrap();
        let lease = Arc::new(tokio::sync::Mutex::new(
            WorkspaceLease::acquire(root.path()).unwrap(),
        ));
        let slot = Slot::default();
        let writer = Arc::new(lease.clone().try_lock_owned().unwrap());
        let preparing = slot.prepare(&writer, "edited");
        assert_eq!(slot.unless_preparing("edited", || true), None);
        assert_eq!(slot.unless_preparing("different", || true), Some(true));
        drop(preparing);
        assert_eq!(slot.unless_preparing("edited", || true), Some(true));
        assert!(slot.active.lock().unwrap().is_none());
        assert_eq!(slot.with_write_lease(&lease, |_| true), Some(true));
        drop(writer);

        let unrelated_writer = lease.try_lock().unwrap();
        assert_eq!(slot.with_write_lease(&lease, |_| true), None);
        drop(unrelated_writer);
        assert_eq!(slot.with_write_lease(&lease, |_| true), Some(true));
    }
}
