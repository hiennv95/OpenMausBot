mod interrupt;
mod mention;
mod steering;
pub(super) use interrupt::{Control, interrupt};
pub(super) use steering::{SteerRequest, Steering, steer};

use super::*;
use crate::workspace::{
    OrderedState, Workspace,
    history::{LiveOutcome, RoomDrain, RoomQueued, RoomRoute, RoomStart, RoomTurn},
    projection::append_snapshot,
};

pub(super) async fn send(
    State(app): State<TurnRouter>,
    Path(room): Path<String>,
    request: Request,
) -> Response {
    let peer = if request.extensions().get::<CompanionSend>().is_some() {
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
    let Ok(permit) = app.pending.clone().try_acquire_owned() else {
        return busy();
    };
    let mut body = match chat_body(request).await {
        Ok(Value::Object(body)) => body,
        Ok(_) => return error(StatusCode::BAD_REQUEST, "body must be a JSON object"),
        Err(refusal) => return *refusal,
    };
    let raw_text = body.remove("text");
    let text = match send_text(&raw_text) {
        Ok(text) => text,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let mode = body.remove("mode");
    if !matches!(mode.as_ref().and_then(Value::as_str), Some("chat" | "goal")) && mode.is_some() {
        return error(StatusCode::BAD_REQUEST, "mode must be chat or goal");
    }
    let thread = match body.remove("threadId") {
        Some(Value::String(thread)) if is_task_id(&thread) => Some(thread),
        Some(_) => return error(StatusCode::BAD_REQUEST, "threadId must be a task id"),
        None => None,
    };
    let Ok(send_id) = super::super::turn_text::parse_send_id(body.remove("sendId")) else {
        return error(
            StatusCode::BAD_REQUEST,
            "sendId must be a client-generated id",
        );
    };
    let picks = match body.remove("mentions") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(ids))
            if ids.len() <= 20
                && ids.iter().all(|id| {
                    id.as_str()
                        .is_some_and(|id| id.len() <= 128 && is_task_id(id))
                }) =>
        {
            ids.into_iter()
                .map(|id| id.as_str().expect("validated bot ID").to_owned())
                .collect()
        }
        _ => {
            return error(
                StatusCode::BAD_REQUEST,
                "mentions must be a list of up to 20 bot ids",
            );
        }
    };
    if mode.as_ref().is_some_and(|mode| mode == "goal")
        || ["pointed", "replyToId", "dataContext"]
            .into_iter()
            .any(|key| body.get(key).is_some_and(|value| !value.is_null()))
    {
        return requires_node();
    }

    let text = text.to_owned();
    match tokio::task::spawn_blocking(move || {
        let workspace = &app.app.workspace;
        let mut state = workspace.state.lock().expect("workspace lock");
        let target = target(
            &state,
            &room,
            thread,
            (&text, &picks),
            send_id.as_ref(),
            peer,
            &app.history,
        )?;
        let active = app
            .room_control
            .lock()
            .expect("room control lock")
            .writer(&room, Some(&target.thread));
        if let Some(lease) = active {
            let queued = History::enqueue_room(
                &lease,
                &room,
                &target.thread,
                text,
                picks,
                send_id.as_ref().map(DesktopSendId::as_str),
            )
            .map_err(|_| Box::new(failed()))?;
            return Ok(queued_response(&target.thread, &queued));
        }
        let lease = app
            .lease
            .clone()
            .try_lock_owned()
            .map_err(|_| Box::new(busy()))?;
        let send_id = send_id.as_ref().map(DesktopSendId::as_str);
        let RoomRoute::Speak(speaker) = target.route else {
            let row = History::record_room_message(&lease, &target.thread, &text, send_id)
                .map_err(|_| Box::new(failed()))?;
            let response = accepted(&target.thread, &row);
            publish_room_message(workspace, &mut state, &room, &target.thread, "message", row);
            return Ok(response);
        };
        let (turn, row) = History::start_room_turn(&lease, target.thread, speaker, &text, send_id)
            .map_err(|_| Box::new(failed()))?;
        let response = accepted(&turn.thread, &row);
        let start = RoomStart {
            turn,
            rows: vec![row],
            prompt: text,
        };
        let worker = Worker {
            app: app.clone(),
            room,
            lease: Arc::new(lease),
            _permit: permit,
        };
        let armed = worker.arm(&mut state, start);
        drop(state);
        tokio::spawn(worker.run(armed));
        Ok::<_, Box<Response>>(response)
    })
    .await
    {
        Ok(Ok(response)) => response,
        Ok(Err(response)) => *response,
        Err(_) => failed(),
    }
}

struct Target {
    thread: String,
    route: RoomRoute,
}

fn target(
    state: &OrderedState,
    room: &str,
    thread: Option<String>,
    (text, picks): (&str, &[String]),
    send_id: Option<&DesktopSendId>,
    peer: FixturePeer,
    history: &History,
) -> Result<Target, Box<Response>> {
    let group = state.snapshot["groups"]
        .as_array()
        .expect("validated groups")
        .iter()
        .find(|group| group["id"] == room)
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "no such group"))?;
    let thread =
        thread.unwrap_or_else(|| group["threadId"].as_str().expect("room thread").to_owned());
    let Some(task) = group["tasks"]
        .as_array()
        .expect("room tasks")
        .iter()
        .find(|task| task["threadId"] == thread)
    else {
        return Err(error(
            StatusCode::CONFLICT,
            "the channel switched tasks before it could receive the message",
        )
        .into());
    };
    if let Some(send_id) = send_id {
        let receipt = history
            .room_receipt(room, &thread, send_id.as_str())
            .map_err(|_| failed())?;
        if let SendReceipt::RoomQueued(queued) = receipt {
            if queued.text == text {
                return Err(queued_response(&thread, &queued).into());
            }
            return Err(error(
                StatusCode::CONFLICT,
                "sendId already belongs to another message",
            )
            .into());
        }
        if let Some(response) = send_receipt(receipt, &thread, text, peer, SendScope::Room) {
            return Err(response.into());
        }
    }
    if task.get("archivedAt").is_some() {
        return Err(requires_node().into());
    }
    let responder = &group["defaultResponder"];
    let bots = state.snapshot["bots"].as_array().expect("validated bots");
    let named = mention::single_member(text, picks, group, bots).map_err(|_| requires_node())?;
    let default = (responder["kind"] == "member").then(|| &responder["botId"]);
    if (named.is_some() || responder["kind"] == "mentions")
        && task["title"] == "New task"
        && task["titleMode"] != "manual"
    {
        return Err(requires_node().into());
    }
    let bot = match (named, default) {
        (Some(bot), _) => bot,
        (None, Some(member))
            if group["memberIds"]
                .as_array()
                .expect("room members")
                .contains(member) =>
        {
            bots.iter()
                .find(|bot| &bot["id"] == member)
                .ok_or_else(requires_node)?
        }
        (None, _) if responder["kind"] == "mentions" => {
            return Ok(Target {
                thread,
                route: RoomRoute::Record,
            });
        }
        _ => return Err(requires_node().into()),
    };
    if bot["hidden"] == true || bot["approvalMode"] != "ask" || bot["autoApprove"] == true {
        return Err(requires_node().into());
    }
    Ok(Target {
        thread,
        route: RoomRoute::Speak(json!({
            "botId": bot["id"], "instanceId": bot["modelSelection"]["instanceId"],
            "name": bot["name"], "color": bot["color"],
        })),
    })
}

fn queued_route(
    app: &TurnRouter,
    state: &OrderedState,
    room: &str,
    thread: &str,
    text: &str,
    picks: &[String],
) -> Option<RoomRoute> {
    let target = target(
        state,
        room,
        Some(thread.to_owned()),
        (text, picks),
        None,
        FixturePeer::Local,
        &app.history,
    )
    .ok()?;
    Some(target.route)
}

fn accepted(thread: &str, row: &Value) -> Response {
    (
        StatusCode::ACCEPTED,
        Json(json!({ "ok": true, "threadId": thread, "message": row })),
    )
        .into_response()
}

fn queued_response(thread: &str, queued: &RoomQueued) -> Response {
    (StatusCode::ACCEPTED, Json(json!({
        "ok": true, "queued": true, "queueId": queued.id, "threadId": thread, "at": queued.queued_at,
    }))).into_response()
}

pub(super) async fn cancel_queued(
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
    let Ok(permit) = app.pending.clone().try_acquire_owned() else {
        return busy();
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let state = app.app.workspace.state.lock().expect("workspace lock");
        if !state.snapshot["groups"]
            .as_array()
            .expect("validated groups")
            .iter()
            .any(|group| group["id"] == room)
        {
            return error(StatusCode::NOT_FOUND, "no such group");
        }
        let active = app
            .room_control
            .lock()
            .expect("room control lock")
            .writer(&room, None);
        let lease = match active {
            Some(lease) => lease,
            None => match app.lease.clone().try_lock_owned() {
                Ok(lease) => Arc::new(lease),
                Err(_) => return busy(),
            },
        };
        match History::cancel_room_queue(&lease, &room, &queue) {
            Ok(QueueCancellation::Removed) => Json(json!({ "ok": true })).into_response(),
            Ok(QueueCancellation::Missing) => {
                error(StatusCode::NOT_FOUND, "no such queued message")
            }
            Ok(QueueCancellation::Private) => requires_node(),
            Err(_) => failed(),
        }
    })
    .await
    .unwrap_or_else(|_| failed())
}

pub(super) fn start_restored(app: &TurnRouter) -> io::Result<()> {
    let targets = app.history.pending_room_threads()?;
    if targets.is_empty() {
        return Ok(());
    }
    let app = app.clone();
    tokio::spawn(async move {
        for (room, thread) in targets {
            if app.app.stopping.has_changed().unwrap_or(true) {
                break;
            }
            let Ok(permit) = app.pending.clone().acquire_owned().await else {
                break;
            };
            let lease = Arc::new(app.lease.clone().lock_owned().await);
            let app = app.clone();
            let launch = tokio::task::spawn_blocking(move || {
                let state_app = app.clone();
                let mut state = state_app
                    .app
                    .workspace
                    .state
                    .lock()
                    .expect("workspace lock");
                let worker = Worker {
                    app,
                    room,
                    lease,
                    _permit: permit,
                };
                let start = worker.drain(&mut state, &thread)?;
                let armed = worker.arm(&mut state, start);
                Some((worker, armed))
            })
            .await;
            if let Ok(Some((worker, armed))) = launch {
                worker.run(armed).await;
            }
        }
    });
    Ok(())
}

struct Worker {
    app: TurnRouter,
    room: String,
    lease: Arc<OwnedMutexGuard<WorkspaceLease>>,
    _permit: OwnedSemaphorePermit,
}

struct Armed {
    running: Arc<Running>,
    prompt: String,
    cancelled: oneshot::Receiver<()>,
    steering: Option<EngineSteering>,
    settle: tokio::sync::watch::Sender<Option<bool>>,
}

impl Worker {
    fn drain(&self, state: &mut OrderedState, thread: &str) -> Option<RoomStart> {
        while !self.app.app.stopping.has_changed().unwrap_or(true) {
            let drain = History::drain_room_queue(
                &self.lease,
                &self.room,
                thread.to_owned(),
                |text, picks| queued_route(&self.app, state, &self.room, thread, text, picks),
            )
            .ok()??;
            match drain {
                RoomDrain::Start(start) => return Some(start),
                RoomDrain::Recorded(rows) => {
                    for row in rows {
                        publish_room_message(
                            &self.app.app.workspace,
                            state,
                            &self.room,
                            thread,
                            "message",
                            row,
                        );
                    }
                }
            }
        }
        None
    }

    fn arm(&self, state: &mut OrderedState, start: RoomStart) -> Armed {
        let (cancel, cancelled) = oneshot::channel();
        let (settle, settled) = tokio::sync::watch::channel(None);
        let running = Arc::new(Running {
            app: self.app.clone(),
            room: self.room.clone(),
            turn: start.turn,
            lease: self.lease.clone(),
        });
        let (steer, steering) = if matches!(
            self.app.engine.mode,
            EngineMode::Slow(_) | EngineMode::LateSteer { .. }
        ) {
            let (sender, requests) = tokio::sync::mpsc::channel(MAX_UNACKNOWLEDGED_STEERS);
            (
                Some(sender),
                Some(EngineSteering::Room(Steering::new(
                    running.clone(),
                    requests,
                ))),
            )
        } else {
            (None, None)
        };
        self.app
            .room_control
            .lock()
            .expect("room control lock")
            .start(
                &running.room,
                &running.turn.thread,
                cancel,
                settled,
                self.lease.clone(),
                steer,
            );
        for row in start.rows {
            running.message(state, "message", row);
        }
        running.status(state, true);
        running.runtime(state, json!({ "type": "turn.started" }));
        Armed {
            running,
            prompt: start.prompt,
            cancelled,
            steering,
            settle,
        }
    }

    async fn run(mut self, mut armed: Armed) {
        loop {
            let Armed {
                running,
                prompt,
                cancelled,
                steering,
                settle,
            } = armed;
            let mut stopping = self.app.app.stopping.clone();
            let outcome = self
                .app
                .engine
                .read_reply(
                    self.lease.directory(),
                    &prompt,
                    steering,
                    None,
                    async {
                        tokio::select! {
                            _ = stopping.changed() => (),
                            _ = cancelled => (),
                        }
                    },
                    |event| running.clone().observe(event),
                )
                .await;
            let finished = tokio::task::spawn_blocking(move || {
                let mut state = self.app.app.workspace.state.lock().expect("workspace lock");
                let saved = running.finish(&mut state, outcome);
                let next = if saved && !self.app.app.stopping.has_changed().unwrap_or(true) {
                    self.drain(&mut state, &running.turn.thread)
                        .map(|start| self.arm(&mut state, start))
                } else {
                    None
                };
                drop(state);
                (saved, next.map(|next| (self, next)))
            })
            .await;
            match finished {
                Ok((saved, Some((worker, next)))) => {
                    settle.send_replace(Some(saved));
                    self = worker;
                    armed = next;
                }
                Ok((saved, None)) => {
                    settle.send_replace(Some(saved));
                    break;
                }
                Err(_) => break,
            }
        }
    }
}

struct Running {
    app: TurnRouter,
    room: String,
    turn: RoomTurn,
    lease: Arc<OwnedMutexGuard<WorkspaceLease>>,
}

impl Running {
    async fn observe(self: Arc<Self>, event: EngineText) -> io::Result<()> {
        match event {
            EngineText::Delta(delta) => {
                let mut state = self.app.app.workspace.state.lock().expect("workspace lock");
                self.runtime(&mut state, json!({ "type": "content.delta", "streamKind": "assistant_text", "delta": delta }));
            }
            EngineText::Committed(text) => {
                tokio::task::spawn_blocking(move || {
                    let mut state = self.app.app.workspace.state.lock().expect("workspace lock");
                    let row = self.turn.append(&self.lease, &text)?;
                    self.message(&mut state, "message", row);
                    self.runtime(&mut state, json!({ "type": "item.completed", "itemType": "assistant_text", "text": text }));
                    Ok::<_, io::Error>(())
                }).await.map_err(io::Error::other)??;
            }
        }
        Ok(())
    }

    fn finish(&self, state: &mut OrderedState, outcome: io::Result<EngineEnd>) -> bool {
        let outcome = match outcome {
            Ok(EngineEnd::Completed(completion)) => Some(LiveOutcome::Answered(completion)),
            Ok(EngineEnd::Stopped(_)) => Some(LiveOutcome::Stopped),
            Err(_) => None,
        };
        let saved = self.turn.settle(&self.lease, outcome.as_ref());
        let persisted = saved.is_ok();
        if let Ok((terminal, digest)) = saved {
            if let Some(row) = terminal {
                self.message(state, "message.patch", row);
            }
            self.message(state, "message", digest);
        }
        self.status(state, false);
        let (ok, reason, cost, usage) = match outcome {
            Some(LiveOutcome::Answered(completion)) => {
                (true, "end_turn", completion.cost, completion.usage)
            }
            Some(LiveOutcome::Stopped | LiveOutcome::Interrupted(_) | LiveOutcome::Cut) => {
                (false, "interrupted", Some(0.0), None)
            }
            None => (false, "error", None, None),
        };
        let mut event = json!({ "type": "turn.completed", "ok": ok && persisted,
            "stopReason": if persisted { reason } else { "error" }, "cost": cost });
        if let Some(usage) = usage {
            event["usage"] = json!(usage);
        }
        self.runtime(state, event);
        self.app
            .room_control
            .lock()
            .expect("room control lock")
            .finish();
        persisted
    }

    fn status(&self, state: &mut OrderedState, working: bool) {
        let group = room_group(state, &self.room);
        let busy = if working {
            self.turn.speaker["botId"].clone()
        } else {
            Value::Null
        };
        let task = group["tasks"]
            .as_array_mut()
            .expect("room tasks")
            .iter_mut()
            .find(|task| task["threadId"] == self.turn.thread)
            .expect("leased room task");
        task["working"] = json!(working);
        task["busyBotId"] = busy.clone();
        if group["threadId"] == self.turn.thread {
            group["working"] = json!(working);
            group["busyBotId"] = busy;
        }
        let mut settings = crate::workspace::snapshot_cache::limit_messages(group, 0);
        for key in ["messages", "hasMore", "activeLeafId"] {
            settings.as_object_mut().expect("room").remove(key);
        }
        self.app
            .app
            .workspace
            .publish_frame(state, "group", json!({ "group": settings }));
    }

    fn message(&self, state: &mut OrderedState, kind: &str, row: Value) {
        publish_room_message(
            &self.app.app.workspace,
            state,
            &self.room,
            &self.turn.thread,
            kind,
            row,
        );
    }

    fn runtime(&self, state: &mut OrderedState, mut event: Value) {
        event["eventId"] = json!(Uuid::new_v4().to_string());
        event["createdAt"] = json!(self.turn.created_at);
        event["provider"] = json!("claudeAgent");
        event["providerInstanceId"] = json!("claude");
        event["threadId"] = json!(self.turn.thread);
        event["turnId"] = json!(self.turn.id);
        self.app
            .app
            .workspace
            .publish_frame(state, "runtime", json!({ "event": event }));
    }
}

fn requires_node() -> Response {
    error(StatusCode::CONFLICT, "room message requires Node execution")
}

fn busy() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "workspace write in progress",
    )
}

fn room_group<'a>(state: &'a mut OrderedState, room: &str) -> &'a mut Value {
    state.snapshot["groups"]
        .as_array_mut()
        .expect("validated groups")
        .iter_mut()
        .find(|group| group["id"] == room)
        .expect("leased room")
}

fn publish_room_message(
    workspace: &Workspace,
    state: &mut OrderedState,
    room: &str,
    thread: &str,
    kind: &str,
    row: Value,
) {
    let group = room_group(state, room);
    let task = group["tasks"]
        .as_array_mut()
        .expect("room tasks")
        .iter_mut()
        .find(|task| task["threadId"] == thread)
        .expect("leased room task");
    if let Some(at) = row["at"].as_u64() {
        task["updatedAt"] = json!(task["updatedAt"].as_u64().unwrap_or_default().max(at));
    }
    let order_at = if row["role"] == "user" {
        row["at"].as_u64()
    } else {
        row["turnCompletedAt"].as_u64()
    };
    if let Some(at) = order_at {
        task["lastThreadOrderAt"] = json!(
            task["lastThreadOrderAt"]
                .as_u64()
                .unwrap_or_default()
                .max(at)
        );
    }
    if group["threadId"] == thread {
        append_snapshot(group, &row);
    }
    workspace.publish_frame(state, kind, json!({ "threadId": thread, "message": row }));
}
