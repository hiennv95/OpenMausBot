use super::{History, Recorder, TurnRouter};
use crate::workspace::audit;
use crate::workspace::fixture_turn::{error, failed, is_task_id, task_thread};
use axum::Json;
use axum::extract::{FromRequest, Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use omb_backend::companion::direct::origin::CompanionApproval;
use omb_backend::template_privacy::redact_credentials;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use std::io;
use std::sync::Arc;
use tokio::sync::oneshot;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(in crate::workspace::fixture_turn) enum Decision {
    Allow,
    Deny,
}

pub(super) struct Pending {
    id: String,
    vote: oneshot::Sender<Vote>,
}

pub(in crate::workspace::fixture_turn) struct Vote {
    pub decision: Decision,
    pub delivered: oneshot::Sender<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Respond {
    #[serde(default, deserialize_with = "present_value")]
    thread_id: Option<Value>,
    request_id: String,
    behavior: Option<String>,
    #[serde(default)]
    always: bool,
    #[serde(default)]
    remember_command: bool,
}

fn present_value<'de, D: Deserializer<'de>>(value: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(value).map(Some)
}

enum Scope {
    Bot(String),
    Thread(String),
}

pub(in crate::workspace::fixture_turn) async fn respond(
    State(app): State<TurnRouter>,
    Path(bot): Path<String>,
    request: Request,
) -> Response {
    respond_to(app, Scope::Bot(bot), request).await
}

pub(in crate::workspace::fixture_turn) async fn respond_in_thread(
    State(app): State<TurnRouter>,
    Path(thread): Path<String>,
    request: Request,
) -> Response {
    respond_to(app, Scope::Thread(thread), request).await
}

async fn respond_to(app: TurnRouter, scope: Scope, request: Request) -> Response {
    if request.extensions().get::<CompanionApproval>().is_none()
        && let Err(refusal) = app
            .app
            .desktop
            .authorize_fixture_mutation(request.headers())
    {
        return crate::protocol::refusal_response(refusal);
    }
    let Ok(Json(body)) = Json::<Respond>::from_request(request, &()).await else {
        return error(StatusCode::BAD_REQUEST, "invalid approval response");
    };
    if body.remember_command || body.always {
        return error(
            StatusCode::FORBIDDEN,
            "this request supports a one-time decision",
        );
    }
    let decision = match body.behavior.as_deref() {
        Some("allow") => Decision::Allow,
        Some("deny") => Decision::Deny,
        Some("answer") => return receipt("unavailable"),
        _ => {
            return error(
                StatusCode::BAD_REQUEST,
                "behavior must be allow, deny, or answer",
            );
        }
    };
    let (bot, thread) = {
        let state = app.app.workspace.state.lock().expect("workspace lock");
        let bots = state.snapshot["bots"].as_array().expect("projected bots");
        match scope {
            Scope::Bot(id) => {
                let Some(bot) = bots.iter().find(|entry| entry["id"] == id) else {
                    return error(StatusCode::NOT_FOUND, "no such bot");
                };
                let requested = match body.thread_id {
                    None => None,
                    Some(Value::String(thread)) if is_task_id(&thread) => Some(thread),
                    _ => return error(StatusCode::BAD_REQUEST, "threadId must be a task id"),
                };
                let Ok(thread) = task_thread(bot, requested) else {
                    return error(StatusCode::NOT_FOUND, "no such task");
                };
                (id, thread)
            }
            Scope::Thread(thread) => {
                let Some(bot) = bots.iter().find(|bot| {
                    bot["tasks"]
                        .as_array()
                        .expect("projected tasks")
                        .iter()
                        .any(|task| task["threadId"] == thread)
                }) else {
                    return error(StatusCode::NOT_FOUND, "no such task");
                };
                (
                    bot["id"].as_str().expect("projected bot ID").to_owned(),
                    thread,
                )
            }
        }
    };
    let (delivered, ack) = oneshot::channel();
    {
        let mut active = app.live.active.lock().expect("live turn lock");
        let Some(active) = active.as_mut().filter(|active| {
            active.bot == bot && active.thread == thread && active.cancel.is_some()
        }) else {
            return receipt("unavailable");
        };
        if active
            .approval
            .as_ref()
            .is_none_or(|ask| ask.id != body.request_id)
        {
            return receipt("unavailable");
        }
        let pending = active.approval.take().expect("matched pending approval");
        if pending
            .vote
            .send(Vote {
                decision,
                delivered,
            })
            .is_err()
        {
            return receipt("unavailable");
        }
    }
    match ack.await {
        Ok(true) => receipt(match decision {
            Decision::Allow => "allowed-once",
            Decision::Deny => "rejected",
        }),
        Ok(false) => failed(),
        Err(_) => receipt("unavailable"),
    }
}

fn receipt(outcome: &str) -> Response {
    Json(json!({ "ok": true, "outcome": outcome })).into_response()
}

impl Recorder {
    fn audit_approval(&self, row: &Value, decision: Option<Decision>) {
        let (verdict, source) = match decision {
            None => ("card-shown", "no-grant"),
            Some(Decision::Allow) => ("user-approved", "user"),
            Some(Decision::Deny) => ("user-denied", "user"),
        };
        let name = {
            let state = self.app.app.workspace.state.lock().expect("workspace lock");
            state.snapshot["bots"]
                .as_array()
                .expect("projected bots")
                .iter()
                .find(|bot| bot["id"] == self.target.bot_id)
                .and_then(|bot| bot["name"].as_str())
                .map(str::to_owned)
        };
        let saved = self.app.audit.append(audit::Journal::Decisions, |at| {
            let card = &row["card"];
            let mut entry = json!({
                "at": at, "decision": verdict, "source": source,
                "threadId": self.target.thread, "botId": self.target.bot_id,
                "tool": card["tool"], "summary": card["subtitle"], "requestId": card["requestId"],
            });
            if let Some(name) = name {
                entry["botName"] = json!(redact_credentials(&name, &[]));
            }
            if decision.is_some() {
                entry["actor"] = json!({ "kind": "loopback" });
            }
            std::iter::once(entry)
        });
        if saved.is_err() {
            eprintln!("Could not append Claude approval decision");
        }
    }

    pub(in crate::workspace::fixture_turn) async fn open_approval(
        self: &Arc<Self>,
    ) -> io::Result<(Value, oneshot::Receiver<Vote>)> {
        let recorder = self.clone();
        let row = tokio::task::spawn_blocking(move || {
            let row = History::open_fixture_approval(
                &recorder.lease,
                &recorder.target.thread,
                &recorder.turn,
                &recorder.user_id,
            )?;
            recorder.audit_approval(&row, None);
            Ok::<_, io::Error>(row)
        })
        .await
        .map_err(io::Error::other)??;
        let (vote, votes) = oneshot::channel();
        let id = row["card"]["requestId"]
            .as_str()
            .expect("approval ID")
            .to_owned();
        let mut running = self.app.live.active.lock().expect("live turn lock");
        let active = running.as_mut().expect("recorder owns the live turn");
        if active.cancel.is_some() {
            active.approval = Some(Pending { id, vote });
        }
        let mut state = self.app.app.workspace.state.lock().expect("workspace lock");
        if let Some(bot) = self.selected_bot(&mut state) {
            super::append_snapshot(bot, &row);
        }
        self.message(&mut state, "message", row.clone());
        Ok((row, votes))
    }

    pub(in crate::workspace::fixture_turn) async fn close_approval(
        self: &Arc<Self>,
        mut row: Value,
        decision: Option<Decision>,
    ) -> io::Result<()> {
        if let Some(active) = self
            .app
            .live
            .active
            .lock()
            .expect("live turn lock")
            .as_mut()
        {
            active.approval.take();
        }
        row["card"]["answered"] = json!(decision.unwrap_or(Decision::Deny));
        row["card"]["dismissed"] = json!(decision.is_none());
        let recorder = self.clone();
        tokio::task::spawn_blocking(move || {
            if decision.is_some() {
                recorder.audit_approval(&row, decision);
            }
            History::close_fixture_approval(&recorder.lease, &recorder.target.thread, &row)?;
            let mut state = recorder
                .app
                .app
                .workspace
                .state
                .lock()
                .expect("workspace lock");
            if let Some(bot) = recorder.selected_bot(&mut state)
                && let Some(saved) = bot["messages"]
                    .as_array_mut()
                    .expect("projected messages")
                    .iter_mut()
                    .find(|stored| stored["id"] == row["id"])
            {
                *saved = row.clone();
            }
            recorder.message(&mut state, "message.patch", row);
            Ok(())
        })
        .await
        .map_err(io::Error::other)?
    }
}
