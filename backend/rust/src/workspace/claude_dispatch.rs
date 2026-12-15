mod control;
mod prepare;

use super::{
    OrderedState,
    claude_turn::{
        ClaudeResultFailure, EngineEnd, EngineText, PreparedTurnCheck, PreparedTurnLimits,
        run_prepared,
    },
    fixture_turn::{interrupt_body, interrupt_selection},
    history::{LiveOutcome, StoredReceipt, TurnStart},
    projection::append_snapshot,
    task_writes::publish_thread_activity_read_state,
    turn_target::{TurnTarget, accepted, dispatch_unavailable},
    turn_text::TurnText,
    writable::{ConversationWrites, error, unpinned_client_refusal},
};
use crate::desktop::FixturePeer;
use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use omb_backend::{
    companion::direct::origin::CompanionStop,
    engine::claude_invocation::{ClaudeCliUnavailable, ClaudeInvocation, LaunchIds},
    harness_mcp::Capabilities,
    registry::{BotReadChange, DesktopSendId},
    workspace_lease::WorkspaceLease,
};
use serde_json::{Value, json};
use std::{io, sync::Arc};
use tokio::sync::{OwnedMutexGuard, oneshot};
use uuid::Uuid;

#[derive(Clone, Default)]
pub(super) struct Dispatch {
    active: Arc<control::ActiveTurns>,
    capabilities: Arc<Capabilities>,
}

impl Dispatch {
    pub(super) fn opt_in() -> Option<Self> {
        (std::env::var("OMB_CONTRACT_CLAUDE_DISPATCH").as_deref() == Ok("1")).then(Self::default)
    }

    pub(super) fn stop_router(self, conversations: ConversationWrites) -> Router {
        Router::new()
            .route("/api/bots/{id}/interrupt", post(stop))
            .with_state((self, conversations))
    }

    pub(super) fn start(
        self,
        conversations: ConversationWrites,
        held: OwnedMutexGuard<WorkspaceLease>,
        target: TurnTarget,
        text: TurnText,
        send_id: Option<&DesktopSendId>,
    ) -> Response {
        let turn_id = Uuid::new_v4().to_string();
        let Some((active, stopped)) =
            self.active
                .register(&target.bot_id, &target.thread, &turn_id)
        else {
            return error(StatusCode::CONFLICT, "this task already has an active turn");
        };
        let (user, created_at) = match conversations.writable.messages.start_bot_turn(
            &held,
            &target.bot_id,
            &target.thread,
            &text,
            send_id.map(DesktopSendId::as_str),
        ) {
            Ok(TurnStart::Started(user, created_at)) => (user, created_at),
            Ok(TurnStart::Existing(StoredReceipt::Accepted(row))) => {
                return accepted(&target.thread, row);
            }
            Ok(TurnStart::ConflictingPayload) => {
                return error(
                    StatusCode::CONFLICT,
                    "sendId already belongs to another message",
                );
            }
            Ok(TurnStart::Existing(StoredReceipt::Cancelled)) => {
                return error(
                    StatusCode::CONFLICT,
                    "this queued sendId was cancelled; send a new message to try again",
                );
            }
            Ok(TurnStart::Existing(_)) => return dispatch_unavailable(),
            Err(cause) => {
                eprintln!("Claude dispatch: could not store the request: {cause}");
                return dispatch_unavailable();
            }
        };
        let mut receipt = user.clone();
        receipt
            .as_object_mut()
            .expect("user row")
            .remove("requestPending");
        let turn = Arc::new(RunningTurn {
            conversations,
            target,
            request_id: user["id"].as_str().expect("user row ID").to_owned(),
            turn_id,
            created_at,
        });
        active.bind(turn.clone());
        turn.started(&held, &user, &receipt);
        let response = accepted(&turn.target.thread, receipt);
        drop(held);

        tokio::spawn(async move {
            turn.run(text, self.capabilities, stopped, active).await;
        });
        response
    }
}

async fn stop(
    State((dispatch, conversations)): State<(Dispatch, ConversationWrites)>,
    Path(bot): Path<String>,
    request: Request,
) -> Response {
    let peer = if request.extensions().get::<CompanionStop>().is_some() {
        FixturePeer::Companion
    } else {
        if let Err(refusal) = conversations.app.desktop.authorize_write(request.headers()) {
            return crate::protocol::refusal_response(refusal);
        }
        FixturePeer::Local
    };
    let body = match interrupt_body(request, 8192).await {
        Ok(body) => body,
        Err(refusal) => return *refusal,
    };
    let (thread, turn) = match interrupt_selection(&body) {
        Ok(selection) => selection,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let held = conversations.writable.lease.lock().await;
    let thread = {
        let state = conversations
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock");
        let Some(bot) = state.snapshot["bots"]
            .as_array()
            .expect("projected bots")
            .iter()
            .find(|row| row["id"] == bot)
        else {
            return error(StatusCode::NOT_FOUND, "no such bot");
        };
        let tasks = bot["tasks"].as_array().expect("projected tasks");
        if thread.is_none()
            && let Some(refusal) = unpinned_client_refusal(&peer, tasks.len())
        {
            return refusal;
        }
        let thread = thread.unwrap_or_else(|| {
            bot["threadId"]
                .as_str()
                .expect("selected thread")
                .to_owned()
        });
        if !tasks.iter().any(|task| task["threadId"] == thread) {
            return error(
                StatusCode::CONFLICT,
                "the bot switched tasks before it could be interrupted",
            );
        }
        thread
    };
    if let Some(owner) = dispatch.active.owner(&bot, &thread, turn.as_deref()) {
        let updated = conversations.writable.messages.cancel_bot_turn(
            &held,
            &thread,
            &owner.turn_id,
            &owner.request_id,
        );
        match updated {
            Ok(Some(row)) => {
                let mut state = conversations
                    .app
                    .workspace
                    .state
                    .lock()
                    .expect("workspace lock");
                owner.message(&mut state, "message.patch", &row, &row);
            }
            Ok(None) => {}
            Err(cause) => {
                eprintln!("Claude dispatch: could not cancel the request: {cause}");
                return dispatch_unavailable();
            }
        }
        let stopped = dispatch
            .active
            .stop(&bot, &thread, Some(&owner.turn_id))
            .expect("matched Claude turn under the workspace lease");
        drop(held);
        return if control::confirmed_stop(stopped).await {
            Json(json!({ "ok": true })).into_response()
        } else {
            dispatch_unavailable()
        };
    }
    if turn.is_some() {
        return Json(json!({ "ok": true, "outcome": "already-stopped" })).into_response();
    }
    Json(json!({ "ok": true })).into_response()
}

struct RunningTurn {
    conversations: ConversationWrites,
    target: TurnTarget,
    request_id: String,
    turn_id: String,
    created_at: String,
}

impl RunningTurn {
    fn started(&self, held: &WorkspaceLease, user: &Value, receipt: &Value) {
        let workspace = &self.conversations.app.workspace;
        let mut state = workspace.state.lock().expect("workspace lock");
        self.set_activity(&mut state, Some(&user["at"]));
        publish_thread_activity_read_state(
            workspace,
            &mut state,
            held,
            &self.target.bot_id,
            &self.target.thread,
            BotReadChange::TurnStarted,
        );
        self.message(&mut state, "message", user, receipt);
    }

    async fn run(
        self: Arc<Self>,
        text: TurnText,
        capabilities: Arc<Capabilities>,
        stopped: oneshot::Receiver<()>,
        active: control::ActiveTurn,
    ) {
        let lease = &self.conversations.writable.lease;
        let mut stopping = self.conversations.app.stopping.clone();
        let mut stop = std::pin::pin!(async move {
            tokio::select! {
                _ = stopped => (),
                _ = stopping.changed() => (),
            }
        });
        let owner = self.clone();
        let owned_lease = lease.clone();
        let preparation = tokio::task::spawn_blocking(move || {
            let held = owned_lease.blocking_lock();
            owner.ensure_pending(&held)?;
            prepare::prepare(
                &owner.conversations,
                &held,
                &owner.target,
                &text,
                &owner.request_id,
            )
        })
        .await;
        let prepared = match preparation {
            Ok(Ok(prepared)) => prepared,
            Ok(Err(cause)) => return self.settle(active, None, Err(cause)).await,
            Err(_) => {
                return self
                    .settle(
                        active,
                        None,
                        Err(io::Error::other("Claude turn preparation failed")),
                    )
                    .await;
            }
        };
        let provider = prepared.instance.instance_id.as_str();
        let launched = async {
            let directory = tempfile::tempdir()?;
            let launch = LaunchIds {
                private_dir: directory
                    .path()
                    .to_str()
                    .ok_or(io::ErrorKind::InvalidInput)?
                    .to_owned(),
                request_id: Uuid::new_v4().to_string(),
            };
            ClaudeInvocation::discover_and_prepare(
                &prepared.request,
                &prepared.instance,
                &prepared.host,
                &launch,
                directory,
                &capabilities,
            )
            .await
        };
        let launched = tokio::select! {
            biased;
            _ = &mut stop => return self.settle(active, None, Ok(EngineEnd::Stopped)).await,
            prepared = launched => prepared,
        };
        let launch = match launched {
            Ok(launch) => launch,
            Err(cause) => {
                return self.settle(active, None, Err(cause)).await;
            }
        };

        let mut ran = false;
        let end =
            run_prepared(
                launch,
                lease,
                |held, phase| {
                    self.ensure_pending(held)?;
                    if matches!(phase, PreparedTurnCheck::BeforeSpawn) {
                        prepared.revalidate(held)?;
                    }
                    Ok(())
                },
                PreparedTurnLimits::PRODUCTION,
                stop,
                || {
                    ran = true;
                    self.runtime(
                        provider,
                        &self.created_at,
                        json!({"type": "turn.started", "engineStart": "cold"}),
                    );
                },
                |event| async {
                    match event {
                    EngineText::Delta(delta) => self.runtime(provider, &self.created_at, json!({
                        "type": "content.delta", "streamKind": "assistant_text", "delta": delta,
                    })),
                    EngineText::Committed(text) => {
                        let turn = self.clone();
                        let provider = provider.to_owned();
                        tokio::task::spawn_blocking(move || turn.commit_reply(&provider, &text))
                            .await.map_err(io::Error::other)??;
                    }
                }
                    Ok(())
                },
            )
            .await;
        self.settle(active, ran.then_some(provider), end).await;
    }

    fn ensure_pending(&self, held: &WorkspaceLease) -> io::Result<()> {
        self.conversations.writable.messages.ensure_pending_request(
            held,
            &self.target.thread,
            &self.request_id,
        )
    }

    fn commit_reply(&self, provider: &str, text: &str) -> io::Result<()> {
        let held = self.conversations.writable.lease.blocking_lock();
        let row = self.conversations.writable.messages.commit_bot_reply(
            &held,
            &self.target,
            &self.turn_id,
            &self.request_id,
            text,
        )?;
        let mut state = self
            .conversations
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock");
        self.message(&mut state, "message", &row, &row);
        self.publish_runtime(
            &mut state,
            provider,
            &self.created_at,
            json!({
                "type": "item.completed", "itemType": "assistant_text", "text": row["text"],
            }),
        );
        Ok(())
    }

    async fn settle(
        self: &Arc<Self>,
        active: control::ActiveTurn,
        provider: Option<&str>,
        end: io::Result<EngineEnd>,
    ) {
        let turn = self.clone();
        let provider = provider.map(str::to_owned);
        let _ = tokio::task::spawn_blocking(move || {
            let held = turn.conversations.writable.lease.blocking_lock();
            let end = if active.stop_requested() {
                Ok(EngineEnd::Stopped)
            } else {
                end
            };
            let result = turn.finish(&held, provider.as_deref(), end);
            active.finish(result.is_ok());
            if let Err(cause) = result {
                eprintln!("Claude dispatch: could not settle the request: {cause}");
            }
        })
        .await;
    }

    fn finish(
        &self,
        held: &WorkspaceLease,
        provider: Option<&str>,
        end: io::Result<EngineEnd>,
    ) -> io::Result<()> {
        let writer = &self.conversations.writable.messages;
        let workspace = &self.conversations.app.workspace;
        let setup = end
            .as_ref()
            .err()
            .and_then(|cause| cause.get_ref()?.downcast_ref::<ClaudeCliUnavailable>())
            .map(|issue| (issue.instance_id.clone(), issue.to_string()));
        let mut failed_result = None;
        let (outcome, event) = match end {
            Ok(EngineEnd::Completed(completion)) => {
                let mut event = json!({"type": "turn.completed", "ok": true, "stopReason": "end_turn", "cost": completion.cost});
                if let Some(usage) = &completion.usage {
                    event["usage"] = json!(usage);
                }
                (Some(LiveOutcome::Answered(completion)), event)
            }
            Ok(EngineEnd::Stopped) => (
                Some(LiveOutcome::Stopped),
                json!({"type": "turn.completed", "ok": false, "stopReason": "interrupted", "cost": null}),
            ),
            Err(cause) => {
                failed_result = cause
                    .into_inner()
                    .and_then(|cause| cause.downcast::<ClaudeResultFailure>().ok());
                let cost = failed_result
                    .as_ref()
                    .and_then(|result| result.completion.cost);
                let reason = failed_result
                    .as_ref()
                    .map_or(Some("error"), |result| result.stop_reason.as_deref());
                let mut event = json!({
                    "type": "turn.completed", "ok": false, "stopReason": reason, "cost": cost,
                });
                if let Some(usage) = failed_result
                    .as_ref()
                    .and_then(|result| result.completion.usage.as_ref())
                {
                    event["usage"] = json!(usage);
                }
                (None, event)
            }
        };
        let bot_id = &self.target.bot_id;
        let thread = &self.target.thread;
        if let Some(outcome) = outcome {
            let saved = writer.finish_bot_turn(
                held,
                &self.target,
                &self.turn_id,
                &self.request_id,
                &outcome,
            )?;
            let mut state = workspace.state.lock().expect("workspace lock");
            self.set_activity(&mut state, None);
            publish_thread_activity_read_state(
                workspace,
                &mut state,
                held,
                bot_id,
                thread,
                BotReadChange::ReplyFinished,
            );
            self.message(&mut state, "message.patch", &saved.user, &saved.user);
            if let Some(terminal) = &saved.terminal {
                self.message(&mut state, "message.patch", terminal, terminal);
            }
            if let Some(stopped) = &saved.stopped {
                self.message(&mut state, "message", stopped, stopped);
            }
            if let Some(provider) = provider {
                self.publish_runtime(&mut state, provider, &saved.created_at, event);
            }
            self.message(&mut state, "message", &saved.digest, &saved.digest);
        } else {
            let (partial, failure, digest) = if let Some(provider) = provider {
                let stored = writer.fail_running_bot_turn(
                    held,
                    &self.target,
                    &self.turn_id,
                    &self.request_id,
                    "Claude turn failed.",
                    failed_result.as_ref().map(|result| &result.completion),
                );
                match stored {
                    Ok((partial, failure, digest)) => (partial, failure, Some(digest)),
                    Err(cause) => {
                        let mut state = workspace.state.lock().expect("workspace lock");
                        self.set_activity(&mut state, None);
                        publish_thread_activity_read_state(
                            workspace,
                            &mut state,
                            held,
                            bot_id,
                            thread,
                            BotReadChange::ActivityEnded,
                        );
                        self.publish_runtime(&mut state, provider, &self.created_at, event);
                        return Err(cause);
                    }
                }
            } else {
                (
                    None,
                    writer.fail_bot_turn_start(
                        held,
                        &self.target,
                        &self.request_id,
                        setup
                            .as_ref()
                            .map_or("Could not start Claude.", |(_, message)| message),
                        setup.is_some(),
                    )?,
                    None,
                )
            };
            let mut state = workspace.state.lock().expect("workspace lock");
            self.set_activity(&mut state, None);
            publish_thread_activity_read_state(
                workspace,
                &mut state,
                held,
                bot_id,
                thread,
                BotReadChange::ActivityEnded,
            );
            if let Some(partial) = partial {
                self.message(&mut state, "message.patch", &partial, &partial);
            }
            if let Some((provider, message)) = &setup {
                self.publish_runtime(
                    &mut state,
                    provider,
                    &self.created_at,
                    json!({"type": "turn.started", "engineStart": "cold"}),
                );
                self.publish_runtime(
                    &mut state,
                    provider,
                    &self.created_at,
                    json!({"type": "runtime.error", "setup": true, "message": message}),
                );
            }
            self.message(&mut state, "message", &failure, &failure);
            if let Some(provider) = provider {
                self.publish_runtime(&mut state, provider, &self.created_at, event);
            }
            if let Some(digest) = digest {
                self.message(&mut state, "message", &digest, &digest);
            }
            if let Some((provider, _)) = &setup {
                self.publish_runtime(&mut state, provider, &self.created_at,
                    json!({"type": "turn.completed", "ok": false, "stopReason": "spawn_error", "cost": null}));
            }
        }
        Ok(())
    }

    fn set_activity(&self, state: &mut OrderedState, started: Option<&Value>) {
        let workspace = &self.conversations.app.workspace;
        let Some(bot) = self.bot(state) else { return };
        let busy = started.is_some();
        let activity = if busy { "working" } else { "idle" };
        if let Some(task) = bot["tasks"]
            .as_array_mut()
            .expect("projected tasks")
            .iter_mut()
            .find(|task| task["threadId"] == self.target.thread)
        {
            task["busy"] = json!(busy);
            task["activity"] = json!(activity);
            if let Some(at) = started {
                task["turnStartedAt"] = at.clone();
            } else {
                task.as_object_mut()
                    .expect("task object")
                    .remove("turnStartedAt");
            }
        }
        let bot_busy = bot["tasks"]
            .as_array()
            .expect("projected tasks")
            .iter()
            .any(|task| task["busy"] == true);
        bot["busy"] = json!(bot_busy);
        bot["activity"] = json!(if bot_busy { "working" } else { "idle" });
        let shown = super::writable::settings(bot);
        workspace.publish(state, shown);
    }

    fn bot<'a>(&self, state: &'a mut OrderedState) -> Option<&'a mut Value> {
        state.snapshot["bots"]
            .as_array_mut()
            .expect("projected bots")
            .iter_mut()
            .find(|bot| bot["id"] == self.target.bot_id)
    }

    fn message(&self, state: &mut OrderedState, kind: &str, stored: &Value, event: &Value) {
        if let Some(bot) = self.bot(state)
            && bot["threadId"] == self.target.thread
        {
            append_snapshot(bot, stored);
        }
        self.conversations.app.workspace.publish_frame(
            state,
            kind,
            json!({ "threadId": self.target.thread, "message": event }),
        );
    }

    fn runtime(&self, provider: &str, created_at: &str, event: Value) {
        let mut state = self
            .conversations
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock");
        self.publish_runtime(&mut state, provider, created_at, event);
    }

    fn publish_runtime(
        &self,
        state: &mut OrderedState,
        provider: &str,
        created_at: &str,
        mut event: Value,
    ) {
        event["eventId"] = json!(Uuid::new_v4().to_string());
        event["createdAt"] = json!(created_at);
        event["provider"] = json!("claudeAgent");
        event["providerInstanceId"] = json!(provider);
        event["threadId"] = json!(self.target.thread);
        event["turnId"] = json!(self.turn_id);
        self.conversations
            .app
            .workspace
            .publish_frame(state, "runtime", json!({ "event": event }));
    }
}
