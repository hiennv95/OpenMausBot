mod agents_mount;
pub(super) mod asks;
mod codex_images;
mod codex_live;
mod codex_notice;
mod codex_turn;
mod compact;
mod control;
mod edit;
mod engine_link;
mod floor;
mod grants;
mod live_step;
pub(super) use grants::outbound;
pub(in crate::workspace) use grants::{
    RuleRefusal, add_command, command_candidate, listed_commands, remove_command,
};

/// Node's 413 for a message that carries too many or too large pictures.
pub(super) fn picture_refusal(lease: &WorkspaceLease, text: &str) -> Option<String> {
    codex_images::extract(text, &lease.configured_directory().join("attachments")).err()
}
mod late;
mod native_skills;
mod prepare;
pub(super) use prepare::pictures_reach;
mod questions;
mod queued;
mod reply;
pub(super) mod steer;
mod takeover;
mod user_skills;

use super::{
    OrderedState, audit,
    claude_turn::{
        ClaudeCleanupFailure, ClaudeResultFailure, EngineEnd, EngineText, PreparedTurnCheck,
        PreparedTurnLimits, TurnHooks, run_prepared,
    },
    history::{
        History, LiveOutcome, RESTART_INTERRUPTED, SendReceipt, Settlement, StartedTurn,
        StoredReceipt, TurnStart, bot_turn_refusal, new_reply_item_id,
    },
    projection::append_snapshot,
    turn_target::{
        TurnTarget, accepted, dispatch_unavailable, hold_message, interrupt_body,
        interrupt_selection, task_thread,
    },
    turn_text::{FollowUp, TurnText},
    writable::{
        ConversationWrites, error, is_task_id, publish_suggested_link,
        publish_thread_activity_read_state, unpinned_client_refusal,
    },
};
use crate::desktop::FixturePeer;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, post},
};
#[cfg(feature = "companion-direct")]
use omb_backend::companion::direct::origin::{CompanionApproval, CompanionStop};
use omb_backend::thread_link::{ThreadLink, last_change_request};
use omb_backend::{
    engine::claude_invocation::{ClaudeCliUnavailable, ClaudeInvocation, LaunchIds},
    registry::{BotReadChange, DesktopSendId, note_bot_thread_asked, note_bot_thread_usage_in},
    workspace_lease::WorkspaceLease,
};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use tokio::sync::{Notify, OwnedMutexGuard, mpsc, oneshot};
use uuid::Uuid;

static SETTLING: AtomicUsize = AtomicUsize::new(0);
static SETTLED: Notify = Notify::const_new();

struct Settling;

impl Settling {
    fn begin() -> Self {
        SETTLING.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for Settling {
    fn drop(&mut self) {
        if SETTLING.fetch_sub(1, Ordering::SeqCst) == 1 {
            SETTLED.notify_waiters();
        }
    }
}

/// Returns once every turn this process dispatched has been written down.
pub(super) async fn drain() {
    loop {
        let settled = SETTLED.notified();
        tokio::pin!(settled);
        settled.as_mut().enable();
        if SETTLING.load(Ordering::SeqCst) == 0 {
            break;
        }
        settled.await;
    }
    codex_turn::close_kept(None).await;
}

#[derive(Debug)]
struct ShutdownCut;

impl std::fmt::Display for ShutdownCut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(RESTART_INTERRUPTED)
    }
}

impl std::error::Error for ShutdownCut {}

/// How a turn ended, for what waits on it.
#[derive(Clone)]
pub(super) struct Ended {
    pub(super) thread: String,
    /// It answered.
    pub(super) ok: bool,
    /// Someone stopped it.
    pub(super) stopped: bool,
    pub(super) text: String,
    pub(super) cost: Option<f64>,
}

pub(super) type EndedHook = Arc<dyn Fn(Ended) + Send + Sync>;

/// A turn whose capabilities are issued and whose engine has not started: what its record needs to begin.
#[derive(Clone)]
pub(super) struct Began {
    pub(super) bot: String,
    pub(super) thread: String,
    pub(super) generation: String,
    pub(super) turn: String,
    /// What the turn was asked, as the engine reads it.
    pub(super) brief: String,
}

/// Told, with the workspace lease held, that the person stopped this conversation; answers the other conversations whose
/// turns must stop with it.
pub(super) type StoppingHook =
    Arc<dyn Fn(&WorkspaceLease, &str, Option<&str>) -> Vec<TurnTarget> + Send + Sync>;

/// What a hand-off a deleted bot asked for, or was asked, ends with.
pub(super) const BOT_STOPPED: &str = "The bot's work was stopped by the server";

pub(super) type BeganHook = Arc<
    dyn Fn(Began) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync,
>;

#[derive(Clone)]
pub(super) struct Dispatch {
    ended: Arc<Mutex<Vec<EndedHook>>>,
    began: Arc<Mutex<Vec<BeganHook>>>,
    stopping: Arc<Mutex<Vec<StoppingHook>>>,
    active: Arc<control::ActiveTurns>,
    /// Each thread's last request dispatched by this process, which an idle Stop cancels.
    latest: Arc<Mutex<HashMap<String, String>>>,
    harness: super::HarnessLink,
    audit: Arc<audit::Audit>,
}

impl Dispatch {
    pub(super) async fn stop_bot(
        &self,
        conversations: &ConversationWrites,
        bot: &str,
        threads: &[String],
    ) -> bool {
        self.active.delete_bot(bot);
        let held = conversations.writable.lease.lock().await;
        let mut settlements = Vec::new();
        for thread in threads {
            for target in self.stopping(&held, thread, Some(BOT_STOPPED)) {
                settlements.extend(self.cut(conversations, &held, &target));
            }
        }
        for thread in self.active.bot_threads(bot) {
            let target = TurnTarget {
                bot_id: bot.to_owned(),
                thread,
            };
            let Some(settled) = self.interrupt(conversations, &held, &target) else {
                return false;
            };
            settlements.push(settled);
        }
        drop(held);
        let mut stopped = true;
        for settled in settlements {
            stopped &= control::confirmed_stop(settled).await;
        }
        codex_turn::close_kept(Some(threads)).await;
        engine_link::forget(threads);
        stopped
    }

    pub(super) fn deleted(&self, bot: &str) {
        self.active.deleted(bot);
    }

    /// Told, and waited for, when a turn's capabilities are issued and before its engine starts.
    pub(super) fn on_began(&self, hook: BeganHook) {
        self.began.lock().expect("began hooks").push(hook);
    }

    /// Told when the person stops a conversation, before its turn is stopped.
    pub(super) fn on_stopping(&self, hook: StoppingHook) {
        self.stopping.lock().expect("stopping hooks").push(hook);
    }

    fn stopping(
        &self,
        lease: &WorkspaceLease,
        thread: &str,
        reason: Option<&str>,
    ) -> Vec<TurnTarget> {
        let hooks = self.stopping.lock().expect("stopping hooks").clone();
        hooks
            .iter()
            .flat_map(|hook| hook(lease, thread, reason))
            .collect()
    }

    /// Told of every turn that ends, once it is written down.
    pub(super) fn on_ended(&self, hook: EndedHook) {
        self.ended.lock().expect("ended hooks").push(hook);
    }

    /// Something is working in this conversation now.
    pub(super) fn engaged(&self, thread: &str) -> bool {
        self.active.engaged(thread)
    }

    /// Stops the turn in this conversation, if one runs, and returns once it has ended.
    pub(super) async fn stop_thread(
        &self,
        conversations: &ConversationWrites,
        bot: &str,
        thread: &str,
    ) -> bool {
        let held = conversations.writable.lease.lock().await;
        let target = TurnTarget {
            bot_id: bot.to_owned(),
            thread: thread.to_owned(),
        };
        let Some(settled) = self.interrupt(conversations, &held, &target) else {
            return true;
        };
        drop(held);
        control::confirmed_stop(settled).await
    }

    /// The person's Stop of one conversation, with what it asked of teammates; whether anything was at work there.
    pub(super) async fn stop_for_person(
        &self,
        conversations: &ConversationWrites,
        bot: &str,
        thread: &str,
    ) -> bool {
        let held = conversations.writable.lease.lock().await;
        let mut settlements: Vec<_> = self
            .stopping(&held, thread, None)
            .iter()
            .filter_map(|target| self.cut(conversations, &held, target))
            .collect();
        let target = TurnTarget {
            bot_id: bot.to_owned(),
            thread: thread.to_owned(),
        };
        settlements.extend(self.interrupt(conversations, &held, &target));
        drop(held);
        let stopped = !settlements.is_empty();
        for settled in settlements {
            control::confirmed_stop(settled).await;
        }
        stopped
    }

    pub(super) fn opt_in(audit: Arc<audit::Audit>, harness: super::HarnessLink) -> Option<Self> {
        (std::env::var("OMB_CLAUDE_DISPATCH").as_deref() == Ok("1")).then(|| {
            History::note_start();
            Self {
                ended: Arc::default(),
                began: Arc::default(),
                stopping: Arc::default(),
                active: Arc::default(),
                latest: Arc::default(),
                harness,
                audit,
            }
        })
    }

    pub(super) fn stop_router(self, conversations: ConversationWrites) -> Router {
        // Held before anything is served, so no new runner can be mistaken for a leftover.
        end_leftover_engines(&conversations);
        if let Ok(queues) = conversations.history.pending_queues() {
            for (bot, thread) in queues {
                let (dispatch, conversations) = (self.clone(), conversations.clone());
                tokio::task::spawn_blocking(move || {
                    dispatch.start_next(conversations, &bot, &thread)
                });
            }
        }
        Router::new()
            .route(
                "/api/bots/{id}/messages/{message}/edit",
                post(edit::edit).layer(DefaultBodyLimit::max(
                    omb_backend::companion::DATA_MESSAGE_BODY_LIMIT,
                )),
            )
            .route("/api/bots/{id}/interrupt", post(stop))
            .route("/api/bots/{id}/compact", post(compact::compact))
            .route(
                "/api/bots/{id}/respond",
                post(respond).layer(DefaultBodyLimit::max(8192)),
            )
            .route(
                "/api/threads/{id}/respond",
                post(respond_in_thread).layer(DefaultBodyLimit::max(8192)),
            )
            .route("/api/bots/{id}/queue/{queue}", delete(queued::cancel))
            .route("/api/bots/{id}/queue/{queue}/steer", post(queued::steer))
            .with_state((self, conversations))
    }

    fn steer(
        &self,
        conversations: &ConversationWrites,
        held: OwnedMutexGuard<WorkspaceLease>,
        target: &TurnTarget,
        text: TurnText,
        origin: SendOrigin<'_>,
    ) -> Response {
        let SendOrigin { send_id, peer, .. } = origin;
        let Some(requests) = self.active.steer_sender(&target.bot_id, &target.thread) else {
            if self.active.stopping(&target.bot_id, &target.thread) {
                return self.queue(conversations, held, target, &text, origin);
            }
            return error(StatusCode::CONFLICT, "this task already has an active turn");
        };
        if requests.is_closed() {
            return self.queue(conversations, held, target, &text, origin);
        }
        drop(held);
        let (response, answer) = oneshot::channel();
        let request = steer::SteerRequest {
            source: steer::SteerSource::Direct {
                text,
                send_id: send_id.map(|id| id.as_str().to_owned()),
            },
            peer,
            response,
        };
        if requests.blocking_send(request).is_err() {
            return error(StatusCode::CONFLICT, "this task already has an active turn");
        }
        answer
            .blocking_recv()
            .unwrap_or_else(|_| error(StatusCode::CONFLICT, "this task already has an active turn"))
    }

    fn queue(
        &self,
        conversations: &ConversationWrites,
        held: OwnedMutexGuard<WorkspaceLease>,
        target: &TurnTarget,
        text: &TurnText,
        origin: SendOrigin<'_>,
    ) -> Response {
        let SendOrigin {
            send_id,
            follow_up,
            peer,
        } = origin;
        let restart = matches!(follow_up, Some(FollowUp::Restart));
        let Ok((receipt, created)) = History::enqueue(
            &held,
            &target.bot_id,
            &target.thread,
            send_id.map(DesktopSendId::as_str),
            text,
            peer,
        ) else {
            return dispatch_unavailable();
        };
        if let SendReceipt::Queued(queued) = &receipt
            && created
        {
            conversations
                .app
                .workspace
                .change_queue(&target.thread, |items| items.push(queued.chip()));
        }
        if restart
            && created
            && let Some(stopped) = self.interrupt(conversations, &held, target)
        {
            drop(held);
            if !tokio::runtime::Handle::current().block_on(control::confirmed_stop(stopped)) {
                return dispatch_unavailable();
            }
        } else {
            drop(held);
        }
        if self
            .active
            .steer_sender(&target.bot_id, &target.thread)
            .is_none()
        {
            self.clone()
                .start_next(conversations.clone(), &target.bot_id, &target.thread);
        }
        steer::replay(receipt, &target.thread, text)
    }

    fn interrupt(
        &self,
        conversations: &ConversationWrites,
        held: &WorkspaceLease,
        target: &TurnTarget,
    ) -> Option<tokio::sync::watch::Receiver<Option<bool>>> {
        let owner = self.active.owner(&target.bot_id, &target.thread)?;
        match conversations.writable.messages.cancel_bot_turn(
            held,
            &owner.target,
            &owner.turn_id,
            &owner.request_id,
        ) {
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
                return None;
            }
        }
        self.active
            .stop(&target.bot_id, &target.thread, Some(&owner.turn_id))
    }

    /// Stops a turn because another conversation was stopped, which leaves no line of its own.
    fn cut(
        &self,
        conversations: &ConversationWrites,
        held: &WorkspaceLease,
        target: &TurnTarget,
    ) -> Option<tokio::sync::watch::Receiver<Option<bool>>> {
        self.active
            .owner(&target.bot_id, &target.thread)?
            .cut
            .store(true, Ordering::Relaxed);
        self.interrupt(conversations, held, target)
    }

    /// Starts the next queued turn of a task whose turn just ended.
    fn start_next(self, conversations: ConversationWrites, bot: &str, thread: &str) {
        let held = conversations.writable.lease.clone().blocking_lock_owned();
        let target = TurnTarget {
            bot_id: bot.to_owned(),
            thread: thread.to_owned(),
        };
        while !conversations.app.stopping.has_changed().unwrap_or(true) {
            let turn_id = Uuid::new_v4().to_string();
            let Some(registered) = self.active.register(bot, thread, &turn_id) else {
                return;
            };
            if recover_stop(&conversations, &held, &target, None).is_err() {
                return;
            }
            let Ok(refusal) = bot_turn_refusal(&held, bot).and_then(|moving| {
                moving.map_or_else(
                    || hold_message(&conversations.app.workspace, &held, bot),
                    |moving| Ok(Some(moving)),
                )
            }) else {
                return;
            };
            let Ok(Some(StartedTurn {
                mut rows,
                prompt,
                created_at,
            })) = History::start_queued_turn(&held, bot, thread, refusal.as_deref())
            else {
                return;
            };
            let queue_ids: Vec<String> = rows
                .iter()
                .filter_map(|row| row["queueId"].as_str().map(str::to_owned))
                .collect();
            conversations.app.workspace.change_queue(thread, |items| {
                items.retain(|item| !queue_ids.iter().any(|id| item["queueId"] == id.as_str()));
            });
            if refusal.is_some() {
                let mut state = conversations
                    .app
                    .workspace
                    .state
                    .lock()
                    .expect("workspace lock");
                for row in &rows {
                    publish_row(&conversations, &target, &mut state, "message", row, row);
                }
                continue;
            }
            let user = rows.pop().expect("started turn request");
            let text = TurnText {
                text: prompt,
                context: None,
                line: None,
                reply: None,
            };
            let launch = Launch {
                edited: false,
                user,
                earlier: rows,
                created_at,
                queue_ids,
                registered,
                turn_id,
            };
            self.launch(conversations, held, target, text, launch);
            return;
        }
    }

    fn launch(
        self,
        conversations: ConversationWrites,
        held: OwnedMutexGuard<WorkspaceLease>,
        target: TurnTarget,
        text: TurnText,
        launch: Launch,
    ) -> Response {
        let Launch {
            user,
            earlier,
            created_at,
            queue_ids,
            registered: (active, stopped, steering),
            turn_id,
            edited,
        } = launch;
        let request_id = user["id"].as_str().expect("user row ID").to_owned();
        if let (Some(at), Some(text)) = (user["at"].as_u64(), user["text"].as_str())
            && let Err(cause) =
                note_bot_thread_asked(&held, &target.bot_id, &target.thread, at, text)
        {
            eprintln!("Claude dispatch: could not record the question on the task: {cause}");
        }
        self.latest
            .lock()
            .expect("latest requests lock")
            .insert(target.thread.clone(), request_id.clone());
        let mut receipt = user.clone();
        receipt
            .as_object_mut()
            .expect("user row")
            .remove("requestPending");
        let turn = Arc::new(RunningTurn {
            conversations,
            target,
            request_id,
            turn_id,
            created_at,
            queue_ids,
            left_question: AtomicBool::new(false),
            credentials: Mutex::default(),
            billing: OnceLock::new(),
            answer: Mutex::default(),
            cut: AtomicBool::new(false),
            driver: OnceLock::new(),
            reason: Mutex::default(),
            interrupted: Mutex::default(),
        });
        active.bind(turn.clone());
        if !earlier.is_empty() {
            let mut state = turn
                .conversations
                .app
                .workspace
                .state
                .lock()
                .expect("workspace lock");
            for row in &earlier {
                turn.message(&mut state, "message", row, row);
            }
        }
        turn.started(&held, &user, &receipt);
        let response = if edited {
            (
                StatusCode::ACCEPTED,
                Json(json!({"ok":true,"message":receipt})),
            )
                .into_response()
        } else {
            accepted(&turn.target.thread, receipt)
        };
        drop(held);

        let asks = (self.active.clone(), self.audit.clone());
        let settling = Settling::begin();
        tokio::spawn(async move {
            let ended = turn
                .clone()
                .run(
                    text,
                    (self.harness.clone(), self.began.clone()),
                    asks,
                    (stopped, steering),
                    active,
                )
                .await;
            drop(settling);
            let hooks = self.ended.lock().expect("ended hooks").clone();
            for hook in hooks {
                hook(Ended {
                    thread: turn.target.thread.clone(),
                    ..ended.clone()
                });
            }
            let next = (
                turn.conversations.clone(),
                turn.target.bot_id.clone(),
                turn.target.thread.clone(),
            );
            let _ = tokio::task::spawn_blocking(move || self.start_next(next.0, &next.1, &next.2))
                .await;
        });
        response
    }

    pub(super) fn start(
        self,
        conversations: ConversationWrites,
        held: OwnedMutexGuard<WorkspaceLease>,
        target: TurnTarget,
        text: TurnText,
        origin: SendOrigin<'_>,
    ) -> Response {
        self.start_as(conversations, held, target, text, origin, false)
    }

    /// A turn nobody asked for in a message: an automation's run. Its request row says so (`automated`), and it never
    /// joins the work of a conversation that is already busy.
    pub(super) fn start_automated(
        self,
        conversations: ConversationWrites,
        held: OwnedMutexGuard<WorkspaceLease>,
        target: TurnTarget,
        text: TurnText,
    ) -> Response {
        let origin = SendOrigin {
            send_id: None,
            follow_up: None,
            peer: FixturePeer::Local,
        };
        self.start_as(conversations, held, target, text, origin, true)
    }

    fn start_as(
        self,
        conversations: ConversationWrites,
        held: OwnedMutexGuard<WorkspaceLease>,
        target: TurnTarget,
        text: TurnText,
        origin: SendOrigin<'_>,
        automated: bool,
    ) -> Response {
        let SendOrigin {
            send_id,
            follow_up,
            peer,
        } = origin;
        let turn_id = Uuid::new_v4().to_string();
        let Some(registered) = self
            .active
            .register(&target.bot_id, &target.thread, &turn_id)
        else {
            if automated {
                return error(
                    StatusCode::CONFLICT,
                    "this thread is already working — interrupt it first",
                );
            }
            return match follow_up {
                None | Some(FollowUp::Steer) => self.steer(
                    &conversations,
                    held,
                    &target,
                    text,
                    SendOrigin {
                        send_id,
                        follow_up,
                        peer,
                    },
                ),
                Some(_) => self.queue(
                    &conversations,
                    held,
                    &target,
                    &text,
                    SendOrigin {
                        send_id,
                        follow_up,
                        peer,
                    },
                ),
            };
        };
        if let Err(cause) = recover_stop(&conversations, &held, &target, None) {
            eprintln!("Claude dispatch: could not settle the stopped request: {cause}");
            return error(StatusCode::CONFLICT, "this task has an unsettled Stop");
        }
        let (user, created_at) = match conversations.writable.messages.start_bot_turn(
            &held,
            &target.bot_id,
            &target.thread,
            &text,
            send_id.map(DesktopSendId::as_str),
        ) {
            Ok(TurnStart::Started(mut user, created_at)) => {
                if automated {
                    match conversations.writable.messages.patch_row(
                        &held,
                        &target.thread,
                        user["id"].as_str().expect("user row ID"),
                        json!({"automated": true}),
                    ) {
                        Ok(Some(row)) => user = row,
                        _ => return dispatch_unavailable(),
                    }
                }
                (user, created_at)
            }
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
            Ok(TurnStart::UnsettledStop) => {
                return error(StatusCode::CONFLICT, "this task has an unsettled Stop");
            }
            Err(cause) => {
                eprintln!("Claude dispatch: could not store the request: {cause}");
                return dispatch_unavailable();
            }
        };
        let launch = Launch {
            edited: false,
            user,
            earlier: Vec::new(),
            created_at,
            queue_ids: Vec::new(),
            registered,
            turn_id,
        };
        self.launch(conversations, held, target, text, launch)
    }
}

struct Launch {
    edited: bool,
    user: Value,
    earlier: Vec<Value>,
    created_at: String,
    queue_ids: Vec<String>,
    registered: (
        control::ActiveTurn,
        oneshot::Receiver<()>,
        mpsc::Receiver<steer::SteerRequest>,
    ),
    turn_id: String,
}

pub(super) fn publish_row(
    conversations: &ConversationWrites,
    target: &TurnTarget,
    state: &mut OrderedState,
    kind: &str,
    stored: &Value,
    event: &Value,
) {
    if let Some(bot) = state.snapshot["bots"]
        .as_array_mut()
        .expect("projected bots")
        .iter_mut()
        .find(|bot| bot["id"] == target.bot_id)
        && bot["threadId"] == target.thread
    {
        append_snapshot(bot, stored);
    }
    conversations.app.workspace.publish_frame(
        state,
        kind,
        json!({ "threadId": target.thread, "message": event }),
    );
}

async fn stop(
    State((dispatch, conversations)): State<(Dispatch, ConversationWrites)>,
    Path(bot): Path<String>,
    request: Request,
) -> Response {
    let peer = match conversations.peer(request.headers(), paired_stop(&request)) {
        Ok(peer) => peer,
        Err(refusal) => return crate::protocol::refusal_response(refusal),
    };
    let body = match interrupt_body(request, 8192).await {
        Ok(body) => body,
        Err(refusal) => return *refusal,
    };
    let (thread, turn) = match interrupt_selection(&body) {
        Ok(selection) => selection,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let held = conversations.writable.lease.clone().lock_owned().await;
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
    let current = dispatch
        .active
        .owner(&bot, &thread)
        .is_some_and(|owner| turn.as_deref().is_none_or(|id| id == owner.turn_id));
    let with_it: Vec<_> = if current || turn.is_none() {
        dispatch
            .stopping(&held, &thread, None)
            .iter()
            .filter_map(|target| dispatch.cut(&conversations, &held, target))
            .collect()
    } else {
        Vec::new()
    };
    tokio::spawn(async move {
        for settled in with_it {
            control::confirmed_stop(settled).await;
        }
    });
    if let Some(owner) = dispatch.active.owner(&bot, &thread) {
        if turn.as_deref().is_some_and(|id| id != owner.turn_id) {
            return Json(json!({ "ok": true, "outcome": "already-stopped" })).into_response();
        }
        let updated = conversations.writable.messages.cancel_bot_turn(
            &held,
            &owner.target,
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
    let target = TurnTarget {
        bot_id: bot,
        thread,
    };
    // A compaction holds the conversation with no turn of its own.
    if turn.is_none()
        && let Some(settled) = dispatch.active.stop(&target.bot_id, &target.thread, None)
    {
        drop(held);
        return if control::confirmed_stop(settled).await {
            Json(json!({ "ok": true })).into_response()
        } else {
            dispatch_unavailable()
        };
    }
    match recover_stop(&conversations, &held, &target, turn.as_deref()) {
        Ok(true) => return Json(json!({ "ok": true })).into_response(),
        Ok(false) => {}
        Err(cause) => {
            eprintln!("Claude dispatch: could not settle the request: {cause}");
            return dispatch_unavailable();
        }
    }
    if turn.is_some() {
        return Json(json!({ "ok": true, "outcome": "already-stopped" })).into_response();
    }
    let latest = dispatch
        .latest
        .lock()
        .expect("latest requests lock")
        .get(&target.thread)
        .cloned();
    if let Some(request_id) = latest {
        match conversations.writable.messages.cancel_idle_request(
            &held,
            &target.thread,
            &request_id,
        ) {
            Ok(Some(row)) => {
                let idle = RunningTurn {
                    conversations: conversations.clone(),
                    target,
                    request_id,
                    turn_id: String::new(),
                    created_at: String::new(),
                    queue_ids: Vec::new(),
                    left_question: AtomicBool::new(false),
                    credentials: Mutex::default(),
                    billing: OnceLock::new(),
                    answer: Mutex::default(),
                    cut: AtomicBool::new(false),
                    driver: OnceLock::new(),
                    reason: Mutex::default(),
                    interrupted: Mutex::default(),
                };
                let mut state = conversations
                    .app
                    .workspace
                    .state
                    .lock()
                    .expect("workspace lock");
                idle.message(&mut state, "message.patch", &row, &row);
            }
            Ok(None) => {}
            Err(cause) => {
                eprintln!("Claude dispatch: could not cancel the request: {cause}");
                return dispatch_unavailable();
            }
        }
    }
    Json(json!({ "ok": true })).into_response()
}

pub(super) fn end_leftover_engines(conversations: &ConversationWrites) {
    match conversations.writable.lease.try_lock() {
        Ok(held) => end_leftover_runners(conversations, &held),
        Err(_) => eprintln!("Claude dispatch: could not check for leftover engines"),
    }
}

fn end_leftover_runners(conversations: &ConversationWrites, held: &WorkspaceLease) {
    let messages = &conversations.writable.messages;
    let threads = match messages.runner_threads(held) {
        Ok(threads) => threads,
        Err(cause) => {
            eprintln!("Claude dispatch: could not check for leftover engines: {cause}");
            return;
        }
    };
    for thread in threads {
        if let Err(cause) = end_runner(conversations, held, &thread) {
            eprintln!("Claude dispatch: could not end a leftover engine: {cause}");
        }
    }
}

fn end_runner(
    conversations: &ConversationWrites,
    held: &WorkspaceLease,
    thread: &str,
) -> io::Result<()> {
    let messages = &conversations.writable.messages;
    if let Some(runner) = messages.runner(held, thread)? {
        runner.terminate()?;
        messages.forget_runner(held, thread)?;
    }
    Ok(())
}

/// Ends an engine that no active turn owns, then settles a Stop that outlived that turn.
fn recover_stop(
    conversations: &ConversationWrites,
    held: &WorkspaceLease,
    target: &TurnTarget,
    exact_turn: Option<&str>,
) -> io::Result<bool> {
    end_runner(conversations, held, &target.thread)?;
    let messages = &conversations.writable.messages;
    messages.confirm_abandoned_stop(held, target, exact_turn)?;
    let Some((turn_id, saved)) = conversations
        .writable
        .messages
        .recover_bot_stop(held, target, exact_turn)?
    else {
        return Ok(false);
    };
    let recovered = RunningTurn {
        conversations: conversations.clone(),
        target: TurnTarget {
            bot_id: target.bot_id.clone(),
            thread: target.thread.clone(),
        },
        request_id: saved.user["id"].as_str().expect("user row ID").to_owned(),
        turn_id,
        created_at: saved.created_at.clone(),
        queue_ids: Vec::new(),
        left_question: AtomicBool::new(false),
        credentials: Mutex::default(),
        billing: OnceLock::new(),
        answer: Mutex::default(),
        cut: AtomicBool::new(false),
        driver: OnceLock::new(),
        reason: Mutex::default(),
        interrupted: Mutex::default(),
    };
    recovered.publish_settlement(held, &saved, None);
    Ok(true)
}

fn paired_stop(request: &Request) -> bool {
    #[cfg(feature = "companion-direct")]
    return request.extensions().get::<CompanionStop>().is_some();
    #[cfg(not(feature = "companion-direct"))]
    {
        let _ = request;
        false
    }
}

fn paired_approval(request: &Request) -> bool {
    #[cfg(feature = "companion-direct")]
    return request.extensions().get::<CompanionApproval>().is_some();
    #[cfg(not(feature = "companion-direct"))]
    {
        let _ = request;
        false
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Respond {
    #[serde(default, deserialize_with = "present_value")]
    thread_id: Option<Value>,
    request_id: String,
    behavior: Option<String>,
    message: Option<String>,
    #[serde(default)]
    always: bool,
    #[serde(default, rename = "rememberCommand")]
    remember_command: Value,
    #[serde(default)]
    allow_turn: Value,
    #[serde(default)]
    dismiss: Value,
    #[cfg(feature = "companion-direct")]
    #[serde(default, rename = "reviewedSha256")]
    reviewed_sha256: Value,
    #[cfg(feature = "companion-direct")]
    #[serde(default, rename = "skillDecisions")]
    skill_decisions: Value,
    #[cfg(feature = "companion-direct")]
    #[serde(default, rename = "reviewedSha256ByStage")]
    reviewed_sha256_by_stage: Value,
}

fn present_value<'de, D: Deserializer<'de>>(value: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(value).map(Some)
}

const DISMISSED_QUESTION: &str =
    "The user closed this question without answering. Use your best judgment and continue.";

async fn respond(
    State((dispatch, conversations)): State<(Dispatch, ConversationWrites)>,
    Path(bot): Path<String>,
    request: Request,
) -> Response {
    answer(dispatch, conversations, Some(bot), None, request).await
}

async fn respond_in_thread(
    State((dispatch, conversations)): State<(Dispatch, ConversationWrites)>,
    Path(thread): Path<String>,
    request: Request,
) -> Response {
    answer(dispatch, conversations, None, Some(thread), request).await
}

async fn answer(
    dispatch: Dispatch,
    conversations: ConversationWrites,
    bot: Option<String>,
    thread: Option<String>,
    request: Request,
) -> Response {
    let peer = match conversations.peer(request.headers(), paired_approval(&request)) {
        Ok(peer) => peer,
        Err(refusal) => return crate::protocol::refusal_response(refusal),
    };
    let Ok(Json(body)) = Json::<Respond>::from_request(request, &()).await else {
        return error(StatusCode::BAD_REQUEST, "invalid approval response");
    };
    let allow = match body.behavior.as_deref() {
        Some("allow") => Some(true),
        Some("deny") => Some(false),
        Some("answer") => None,
        _ => {
            return error(
                StatusCode::BAD_REQUEST,
                "behavior must be allow, deny, or answer",
            );
        }
    };
    let (bot, thread) = {
        let state = conversations
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock");
        let bots = state.snapshot["bots"].as_array().expect("projected bots");
        match (bot, thread) {
            (Some(id), _) => {
                let Some(stored) = bots.iter().find(|entry| entry["id"] == id) else {
                    return error(StatusCode::NOT_FOUND, "no such bot");
                };
                let requested = match body.thread_id {
                    None => None,
                    Some(Value::String(thread)) if is_task_id(&thread) => Some(thread),
                    _ => return error(StatusCode::BAD_REQUEST, "threadId must be a task id"),
                };
                let Ok(thread) = task_thread(stored, requested) else {
                    return error(StatusCode::NOT_FOUND, "no such task");
                };
                (id, thread)
            }
            (None, Some(thread)) => {
                let Some(stored) = bots.iter().find(|bot| {
                    bot["tasks"]
                        .as_array()
                        .expect("projected tasks")
                        .iter()
                        .any(|task| task["threadId"] == thread)
                }) else {
                    return error(StatusCode::NOT_FOUND, "no such task");
                };
                (
                    stored["id"].as_str().expect("projected bot ID").to_owned(),
                    thread,
                )
            }
            (None, None) => unreachable!("respond routes name a bot or a thread"),
        }
    };
    #[cfg(feature = "companion-direct")]
    if let Some(behavior) = body.behavior.as_deref() {
        let workspace = conversations.app.workspace.clone();
        let directory = conversations
            .writable
            .lease
            .lock()
            .await
            .directory()
            .to_owned();
        let (thread, request, behavior) =
            (thread.clone(), body.request_id.clone(), behavior.to_owned());
        let skill_answer = super::wired::SkillAnswer {
            behavior,
            reviewed_sha256: body.reviewed_sha256.as_str().map(str::to_owned),
            decisions: body.skill_decisions.as_object().cloned(),
            reviewed_sha256_by_stage: body.reviewed_sha256_by_stage.as_object().cloned(),
        };
        let skill = tokio::task::spawn_blocking(move || {
            super::wired::resolve_skill_card(
                &workspace,
                &directory,
                &thread,
                &request,
                skill_answer,
            )
        })
        .await
        .unwrap_or_else(|_| Some(dispatch_unavailable()));
        if let Some(response) = skill {
            return response;
        }
    }
    let remember = body.remember_command == true;
    if remember && !(allow == Some(true) && dispatch.active.rememberable(&thread, &body.request_id))
    {
        return error(
            StatusCode::FORBIDDEN,
            "This live request does not contain a command that can be saved. Allow it once instead.",
        );
    }
    if dispatch.active.asks_question(&thread, &body.request_id)
        && (body.dismiss == true || body.message.as_deref() == Some(DISMISSED_QUESTION))
    {
        return error(
            StatusCode::CONFLICT,
            "answer this question before dismissing it",
        );
    }
    let words = allow.is_none();
    let allow = allow.unwrap_or(false);
    let late = late::LateAnswer {
        request_id: body.request_id.clone(),
        message: body.message.clone(),
        dismiss: body.dismiss == true,
        words,
        peer,
    };
    let (delivered, ack) = oneshot::channel();
    let vote = asks::Vote {
        allow,
        message: body.message,
        always: body.always,
        remember,
        turn: body.allow_turn == true,
        words,
        delivered,
    };
    let open = !matches!(
        dispatch
            .active
            .answer(&bot, &thread, &body.request_id, vote),
        control::Answered::NotOpen
    );
    let ack = if open { ack.await.ok() } else { None };
    match ack {
        Some(true) => answered(match (words, allow) {
            (true, _) => "answered",
            (false, true) => "allowed-once",
            (false, false) => "rejected",
        }),
        Some(false) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "couldn't save that conversation",
        ),
        None => {
            let target = TurnTarget {
                bot_id: bot,
                thread,
            };
            tokio::task::spawn_blocking(move || dispatch.answer_late(conversations, target, late))
                .await
                .unwrap_or_else(|_| dispatch_unavailable())
        }
    }
}

fn answered(outcome: &str) -> Response {
    Json(json!({ "ok": true, "outcome": outcome })).into_response()
}

pub(super) struct SendOrigin<'a> {
    pub(super) send_id: Option<&'a DesktopSendId>,
    pub(super) follow_up: Option<FollowUp>,
    pub(super) peer: FixturePeer,
}

struct RunningTurn {
    conversations: ConversationWrites,
    target: TurnTarget,
    request_id: String,
    turn_id: String,
    created_at: String,
    /// The queued sends this turn took, still marked dispatching until it settles.
    queue_ids: Vec<String>,
    /// The turn ended with a question card still open, which the task keeps showing.
    left_question: AtomicBool,
    credentials: Mutex<Vec<String>>,
    /// How this turn's engine is paid, as its status last said.
    billing: OnceLock<Value>,
    /// The last words it committed.
    answer: Mutex<String>,
    /// Another conversation's stop is ending it.
    cut: AtomicBool,
    /// The engine's driver as runtime events name it; unset for a Claude turn.
    driver: OnceLock<&'static str>,
    /// What the engine itself said a failed turn failed on.
    /// The latest engine error of the turn; a turn that then completes has none.
    reason: Mutex<Option<(String, Value)>>,
    /// What a Codex turn reported as it ended on a stop.
    interrupted: Mutex<Option<super::history::Completion>>,
}

impl RunningTurn {
    fn started(&self, held: &WorkspaceLease, user: &Value, receipt: &Value) {
        let workspace = &self.conversations.app.workspace;
        let mut state = workspace.state.lock().expect("workspace lock");
        if user["role"] == "user" {
            super::history::reopen_handed(
                workspace,
                &mut state,
                held,
                self.conversations.writable.stored(),
                (&self.target.bot_id, &self.target.thread),
            );
        }
        self.set_activity(&mut state, Some(&user["at"]));
        publish_thread_activity_read_state(
            workspace,
            &mut state,
            held,
            &self.target.bot_id,
            &self.target.thread,
            if user["role"] == "bot" {
                BotReadChange::ActivityEnded
            } else {
                BotReadChange::TurnStarted
            },
            Some(&self.conversations.writable),
        );
        self.message(&mut state, "message", user, receipt);
    }

    async fn run(
        self: Arc<Self>,
        text: TurnText,
        (harness, began_hooks): (super::HarnessLink, Arc<Mutex<Vec<BeganHook>>>),
        (turns, audit): (Arc<control::ActiveTurns>, Arc<audit::Audit>),
        (stopped, steering): (oneshot::Receiver<()>, mpsc::Receiver<steer::SteerRequest>),
        active: control::ActiveTurn,
    ) -> Ended {
        let lease = &self.conversations.writable.lease;
        let mut stopping = self.conversations.app.stopping.clone();
        let mut stop = std::pin::pin!(async move {
            tokio::select! {
                _ = stopped => (),
                _ = stopping.changed() => (),
            }
        });
        let brief = text.text.clone();
        let owner = self.clone();
        let owned_lease = lease.clone();
        let hook_url = harness.url.clone();
        let capabilities = harness.capabilities.clone();
        let preparation = tokio::task::spawn_blocking(move || {
            let held = owned_lease.blocking_lock();
            owner.ensure_pending(&held)?;
            prepare::prepare(
                &owner.conversations,
                &held,
                &owner.target,
                &text,
                &owner.request_id,
                &hook_url,
            )
        })
        .await;
        let prepared = match preparation {
            Ok(Ok(prepared)) => prepared,
            Ok(Err(cause)) => return self.settle(active, None, Err(cause), None).await,
            Err(_) => {
                return self
                    .settle(
                        active,
                        None,
                        Err(io::Error::other("Claude turn preparation failed")),
                        None,
                    )
                    .await;
            }
        };
        if let Some(cwd) = prepared.pinned_cwd() {
            let fields = serde_json::Map::from_iter([("cwd".to_owned(), json!(cwd))]);
            if let Some(mut stored) = self.conversations.writable.stored() {
                stored.set_task_fields(&self.target.bot_id, &self.target.thread, &fields);
            }
            let mut state = self
                .conversations
                .app
                .workspace
                .state
                .lock()
                .expect("workspace lock");
            if let Some(task) = state.snapshot["bots"]
                .as_array_mut()
                .into_iter()
                .flatten()
                .find(|bot| bot["id"] == self.target.bot_id)
                .and_then(|bot| bot["tasks"].as_array_mut())
                .and_then(|tasks| {
                    tasks
                        .iter_mut()
                        .find(|task| task["threadId"] == self.target.thread)
                })
                .and_then(Value::as_object_mut)
            {
                task.insert("cwd".into(), json!(cwd));
            }
        }
        let prepared = match prepared {
            prepare::Prepared::Claude(prepared) => *prepared,
            prepare::Prepared::Engine(prepared) => {
                let instance = prepared.instance_id.clone();
                let finished = codex_turn::run(
                    &self,
                    *prepared,
                    (&harness, &began_hooks, brief),
                    (turns, audit, steering),
                    &mut stop,
                )
                .await;
                let provider = finished.ran.then_some(instance);
                return self
                    .settle(active, provider.as_deref(), finished.end, finished.link)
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
            _ = &mut stop => return self.settle(active, None, Ok(EngineEnd::Stopped(None)), None).await,
            prepared = launched => prepared,
        };
        let launch = match launched {
            Ok(launch) => launch,
            Err(cause) => {
                return self.settle(active, None, Err(cause), None).await;
            }
        };

        let began = Began {
            bot: self.target.bot_id.clone(),
            thread: self.target.thread.clone(),
            generation: launch.generation().to_owned(),
            turn: self.turn_id.clone(),
            brief,
        };
        let hooks = began_hooks.lock().expect("began hooks").clone();
        for hook in hooks {
            hook(began.clone()).await;
        }
        let mut reply_stream = reply::Stream::new(&launch.invocation.env);
        let mut session_credentials: Vec<_> = reply_stream
            .held_credentials()
            .into_iter()
            .map(str::to_owned)
            .collect();
        session_credentials.extend(
            launch
                .invocation
                .env
                .iter()
                .filter(|(name, value)| {
                    omb_backend::template_privacy::secret_name(name) && !value.is_empty()
                })
                .map(|(_, value)| value.clone()),
        );
        session_credentials.sort_unstable();
        session_credentials.dedup();
        *self.credentials.lock().expect("turn credentials lock") = session_credentials.clone();
        let asks = asks::Asks {
            turn: self.clone(),
            turns,
            audit,
            provider: provider.to_owned(),
            held: session_credentials.clone(),
            cwd: std::fs::canonicalize(&launch.invocation.cwd)
                .ok()
                .and_then(|cwd| cwd.into_os_string().into_string().ok()),
            turn_allowed: Mutex::default(),
        };
        let cli = prepared.instance.cli.clone();
        let status =
            tokio::spawn(async move { super::engine_fill::claude_snapshot(&cli, false).await });
        let mut ran = false;
        let mut active_item = None;
        let mut suggested_link = None;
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
                (stop, TurnHooks::dispatch(&asks, steer::Steering::new(self.clone(), steering))),
                (
                    |held, runner| {
                        let runner = runner.ok_or_else(|| {
                            io::Error::other("Claude runner cannot be identified")
                        })?;
                        self.conversations.writable.messages.record_runner(
                            held,
                            &self.target.thread,
                            &runner,
                        )?;
                        ran = true;
                        self.runtime(
                            provider,
                            &self.created_at,
                            json!({"type": "turn.started", "engineStart": "cold"}),
                        );
                        Ok(())
                    },
                    |session, model| {
                        let mut event = json!({"type": "session.started", "sessionId": session});
                        if let Some(model) = model.as_ref().and_then(Value::as_str) {
                            let held: Vec<_> = session_credentials.iter().map(String::as_str).collect();
                            event["model"] = json!(reply::finished(model, &held));
                        }
                        self.runtime(provider, &self.created_at, event);
                    },
                ),
                |event| {
                    let event = match event {
                        EngineText::Delta(delta) => EngineText::Delta(reply_stream.delta(delta)),
                        EngineText::Committed(text) => {
                            reply_stream.finish_item();
                            EngineText::Committed(reply::finished(&text, &reply_stream.held_credentials()))
                        }
                    };
                    if let EngineText::Committed(text) = &event
                        && let Some(link) = last_change_request(text)
                    {
                        suggested_link = ThreadLink::parse(link);
                    }
                    let item_id = match &event {
                        EngineText::Delta(delta) if delta.is_empty() => None,
                        EngineText::Delta(delta) if active_item.is_none() && delta.trim().is_empty() => None,
                        EngineText::Delta(_) => Some(active_item.get_or_insert_with(new_reply_item_id).clone()),
                        EngineText::Committed(_) => Some(active_item.take().unwrap_or_else(new_reply_item_id)),
                    };
                    let turn = &self;
                    async move {
                        let Some(item_id) = item_id else { return Ok(()) };
                        match event {
                            EngineText::Delta(delta) => turn.runtime(provider, &turn.created_at, json!({
                                "type": "content.delta", "streamKind": "assistant_text", "delta": delta, "itemId": item_id,
                            })),
                            EngineText::Committed(text) => {
                                let turn = turn.clone();
                                let provider = provider.to_owned();
                                tokio::task::spawn_blocking(move || turn.commit_reply(&provider, &text, &item_id))
                                    .await.map_err(io::Error::other)??;
                            }
                        }
                        Ok(())
                    }
                },
            )
            .await;
        if let Ok(status) = status.await {
            let _ = self.billing.set(status["billing"].clone());
        }
        if ran {
            let change = match &end {
                Ok(EngineEnd::Completed(_)) => Some(takeover::Change::Worked),
                Err(cause)
                    if cause
                        .get_ref()
                        .is_some_and(|e| e.is::<super::claude_turn::ClaudeSignedOut>()) =>
                {
                    Some(takeover::Change::SignedOut)
                }
                _ => None,
            };
            if let Some(change) = change {
                let model = prepared.request.model().unwrap_or_default();
                takeover::record(&self, provider, model, change).await;
            }
        }
        self.settle(active, ran.then_some(provider), end, suggested_link)
            .await
    }

    fn ensure_pending(&self, held: &WorkspaceLease) -> io::Result<()> {
        self.conversations.writable.messages.ensure_pending_request(
            held,
            &self.target.thread,
            &self.request_id,
        )
    }

    fn commit_reply(&self, provider: &str, text: &str, item_id: &str) -> io::Result<()> {
        let held = self.conversations.writable.lease.blocking_lock();
        let row = self.conversations.writable.messages.commit_bot_reply(
            &held,
            &self.target,
            &self.turn_id,
            &self.request_id,
            text,
            item_id,
        )?;
        if let Some(text) = row["text"].as_str() {
            *self.answer.lock().expect("turn answer lock") = text.to_owned();
        }
        let mut state = self
            .conversations
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock");
        self.publish_runtime(
            &mut state,
            provider,
            &self.created_at,
            json!({
                "type": "item.completed", "itemType": "assistant_text", "text": row["text"], "itemId": item_id,
            }),
        );
        self.message(&mut state, "message", &row, &row);
        Ok(())
    }

    async fn settle(
        self: &Arc<Self>,
        active: control::ActiveTurn,
        provider: Option<&str>,
        end: io::Result<EngineEnd>,
        suggested_link: Option<ThreadLink>,
    ) -> Ended {
        let turn = self.clone();
        let provider = provider.map(str::to_owned);
        tokio::task::spawn_blocking(move || {
            let held = turn.conversations.writable.lease.blocking_lock();
            let stop_requested = active.stop_requested();
            let cleanup_failed = end
                .as_ref()
                .err()
                .and_then(io::Error::get_ref)
                .is_some_and(|cause| cause.is::<ClaudeCleanupFailure>());
            if !cleanup_failed
                && let Err(cause) = turn
                    .conversations
                    .writable
                    .messages
                    .forget_runner(&held, &turn.target.thread)
            {
                eprintln!("Claude dispatch: could not forget the runner: {cause}");
            }
            let end = if !stop_requested
                && matches!(end, Ok(EngineEnd::Stopped(_)))
                && turn
                    .conversations
                    .app
                    .stopping
                    .has_changed()
                    .unwrap_or(true)
            {
                Err(io::Error::other(ShutdownCut))
            } else {
                end
            };
            let (answered, stopped) = (
                matches!(end, Ok(EngineEnd::Completed(_))),
                stop_requested || matches!(end, Ok(EngineEnd::Stopped(_))),
            );
            let cost = match &end {
                Ok(EngineEnd::Stopped(cost)) => *cost,
                Ok(EngineEnd::Completed(completion)) => completion.cost,
                Err(cause) => cause
                    .get_ref()
                    .and_then(|cause| cause.downcast_ref::<ClaudeResultFailure>())
                    .and_then(|failure| failure.completion.cost),
            };
            let result = if stop_requested && !cleanup_failed {
                turn.conversations
                    .writable
                    .messages
                    .confirm_stop_runner_exit(&held, &turn.target, &turn.turn_id, &turn.request_id)
                    .and_then(|()| {
                        turn.finish(
                            &held,
                            provider.as_deref(),
                            Ok(EngineEnd::Stopped(cost)),
                            None,
                        )
                    })
            } else if stop_requested {
                end.map(drop)
            } else {
                turn.finish(&held, provider.as_deref(), end, suggested_link)
            };
            if result.is_err() && stop_requested && !cleanup_failed {
                let workspace = &turn.conversations.app.workspace;
                let mut state = workspace.state.lock().expect("workspace lock");
                turn.set_activity(&mut state, None);
                publish_thread_activity_read_state(
                    workspace,
                    &mut state,
                    &held,
                    &turn.target.bot_id,
                    &turn.target.thread,
                    BotReadChange::ActivityEnded,
                    Some(&turn.conversations.writable),
                );
                if let Some(provider) = &provider {
                    turn.publish_runtime(
                        &mut state,
                        provider,
                        &turn.created_at,
                        stopped_event(cost),
                    );
                }
            }
            if let Err(cause) = History::release_dispatched(&held, &turn.queue_ids) {
                eprintln!("Claude dispatch: could not release the queued sends: {cause}");
            }
            active.finish(result.is_ok());
            let settled = result.is_ok();
            if let Err(cause) = result {
                eprintln!("Claude dispatch: could not settle the request: {cause}");
            }
            Ended {
                thread: String::new(),
                ok: answered && settled,
                stopped,
                text: turn.answer.lock().expect("turn answer lock").clone(),
                cost,
            }
        })
        .await
        .unwrap_or(Ended {
            thread: String::new(),
            ok: false,
            stopped: false,
            text: String::new(),
            cost: None,
        })
    }

    fn finish(
        &self,
        held: &WorkspaceLease,
        provider: Option<&str>,
        end: io::Result<EngineEnd>,
        suggested_link: Option<ThreadLink>,
    ) -> io::Result<()> {
        let writer = &self.conversations.writable.messages;
        let workspace = &self.conversations.app.workspace;
        let setup = end
            .as_ref()
            .err()
            .and_then(|cause| cause.get_ref()?.downcast_ref::<ClaudeCliUnavailable>())
            .map(|issue| (issue.instance_id.clone(), issue.to_string()));
        let cut = end
            .as_ref()
            .err()
            .and_then(io::Error::get_ref)
            .is_some_and(|cause| cause.is::<ShutdownCut>());
        let mut failed_result = None;
        let (outcome, event) = match end {
            Ok(EngineEnd::Completed(completion)) => {
                let stop_reason = match self.driver.get() {
                    Some(_) => Value::Null,
                    None => json!("end_turn"),
                };
                let mut event = json!({"type": "turn.completed", "ok": true, "stopReason": stop_reason, "cost": completion.cost});
                if let Some(usage) = &completion.usage {
                    event["usage"] = json!(usage);
                }
                (Some(LiveOutcome::Answered(completion)), event)
            }
            Ok(EngineEnd::Stopped(cost)) => (
                Some(if self.cut.load(Ordering::Relaxed) {
                    LiveOutcome::Cut
                } else if let Some(completion) =
                    self.interrupted.lock().expect("interrupted").take()
                {
                    LiveOutcome::Interrupted(completion)
                } else {
                    LiveOutcome::Stopped
                }),
                {
                    let mut event = stopped_event(cost);
                    if let Some((_, facts)) = self.reason.lock().expect("turn reason").as_ref()
                        && facts["stopReason"].is_string()
                    {
                        event["stopReason"] = facts["stopReason"].clone();
                    }
                    event
                },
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
                if self
                    .reason
                    .lock()
                    .expect("turn reason")
                    .as_ref()
                    .is_some_and(|(_, facts)| facts["unsent"] == true)
                {
                    event["unsent"] = json!(true);
                }
                (None, event)
            }
        };
        let bot_id = &self.target.bot_id;
        let thread = &self.target.thread;
        let completion = match &outcome {
            Some(LiveOutcome::Answered(completion) | LiveOutcome::Interrupted(completion)) => {
                Some(completion)
            }
            _ => failed_result.as_ref().map(|result| &result.completion),
        };
        if let Some(completion) = completion {
            let mut usage = completion
                .usage
                .as_ref()
                .map(serde_json::to_value)
                .transpose()?
                .unwrap_or_else(|| json!({}));
            usage["costUsd"] = json!(completion.cost);
            usage["billing"] = json!(self.billing.get());
            let written = note_bot_thread_usage_in(
                held,
                bot_id,
                thread,
                &usage,
                (completion.context_tokens, completion.context_window),
            )?;
            self.show_task_fields(bot_id, thread, &written);
        }
        if let Some(outcome) = outcome {
            let saved = writer.finish_bot_turn(
                held,
                &self.target,
                &self.turn_id,
                &self.request_id,
                &outcome,
            )?;
            if let Err(cause) = History::end_cut_turns(held, thread) {
                eprintln!("Claude dispatch: could not end Node's record of a cut turn: {cause}");
            }
            if matches!(outcome, LiveOutcome::Answered(_))
                && let Some(link) = suggested_link
            {
                let mut state = workspace.state.lock().expect("workspace lock");
                if publish_suggested_link(workspace, &mut state, held, bot_id, thread, &link)
                    && let Some(mut stored) = self.conversations.writable.stored()
                {
                    stored.suggest_link(bot_id, thread, &link);
                }
            }
            self.publish_settlement(held, &saved, provider.map(|provider| (provider, event)));
        } else {
            let mut notices = None;
            let (partial, failure, digest) = if let Some(provider) = provider {
                let reason = self.reason.lock().expect("turn reason").clone();
                let stored = writer.fail_running_bot_turn(
                    held,
                    &self.target,
                    &self.turn_id,
                    &self.request_id,
                    match &reason {
                        _ if cut => (RESTART_INTERRUPTED, &Value::Null),
                        Some((cause, facts)) => (cause.as_str(), facts),
                        None => ("Claude turn failed.", &Value::Null),
                    },
                    failed_result.as_ref().map(|result| &result.completion),
                );
                match stored {
                    Ok((partial, failure, notice, digest)) => {
                        notices = notice;
                        (partial, failure, Some(digest))
                    }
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
                            Some(&self.conversations.writable),
                        );
                        self.publish_runtime(&mut state, provider, &self.created_at, event);
                        return Err(cause);
                    }
                }
            } else {
                (
                    None,
                    Some(writer.fail_bot_turn_start(
                        held,
                        &self.target,
                        &self.request_id,
                        setup.as_ref().map_or(
                            if cut {
                                RESTART_INTERRUPTED
                            } else {
                                "Could not start Claude."
                            },
                            |(_, message)| message,
                        ),
                        setup.is_some(),
                    )?),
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
                Some(&self.conversations.writable),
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
            if let Some(failure) = &failure {
                self.message(&mut state, "message", failure, failure);
            }
            if let Some(notice) = &notices {
                self.message(&mut state, "message", notice, notice);
            }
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

    fn show_task_fields(
        &self,
        bot_id: &str,
        thread: &str,
        fields: &serde_json::Map<String, Value>,
    ) {
        if let Some(mut stored) = self.conversations.writable.stored() {
            stored.set_task_fields(bot_id, thread, fields);
        }
        let mut state = self
            .conversations
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock");
        if let Some(task) = state.snapshot["bots"]
            .as_array_mut()
            .into_iter()
            .flatten()
            .find(|bot| bot["id"] == bot_id)
            .and_then(|bot| bot["tasks"].as_array_mut())
            .and_then(|tasks| tasks.iter_mut().find(|task| task["threadId"] == thread))
            && let Some(usage) = fields.get("usage")
        {
            task["usage"] = usage.clone();
        }
    }

    fn publish_settlement(
        &self,
        held: &WorkspaceLease,
        saved: &Settlement,
        runtime: Option<(&str, Value)>,
    ) {
        let workspace = &self.conversations.app.workspace;
        let mut state = workspace.state.lock().expect("workspace lock");
        self.set_activity(&mut state, None);
        publish_thread_activity_read_state(
            workspace,
            &mut state,
            held,
            &self.target.bot_id,
            &self.target.thread,
            if saved.user["role"] == "bot" {
                BotReadChange::ActivityEnded
            } else {
                BotReadChange::ReplyFinished
            },
            Some(&self.conversations.writable),
        );
        if saved.user["role"] == "user" {
            self.message(&mut state, "message.patch", &saved.user, &saved.user);
        }
        if let Some(terminal) = &saved.terminal {
            self.message(&mut state, "message.patch", terminal, terminal);
        }
        if let Some(stopped) = &saved.stopped {
            self.message(&mut state, "message", stopped, stopped);
        }
        if let Some((provider, event)) = runtime {
            self.publish_runtime(&mut state, provider, &saved.created_at, event);
        }
        self.message(&mut state, "message", &saved.digest, &saved.digest);
    }

    fn set_activity(&self, state: &mut OrderedState, started: Option<&Value>) {
        let workspace = &self.conversations.app.workspace;
        let Some(bot) = self.bot(state) else { return };
        let busy = started.is_some();
        let waiting = self.left_question.load(Ordering::Relaxed);
        let unusable = self
            .reason
            .lock()
            .expect("turn reason")
            .as_ref()
            .is_some_and(|(_, facts)| facts["setup"] == true);
        let resting = if waiting || unusable {
            "waiting-on-you"
        } else {
            "idle"
        };
        let activity = if busy { "working" } else { resting };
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
        bot["activity"] = json!(if bot_busy { "working" } else { resting });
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
        publish_row(
            &self.conversations,
            &self.target,
            state,
            kind,
            stored,
            event,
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
        event["provider"] = json!(self.driver.get().copied().unwrap_or("claudeAgent"));
        event["providerInstanceId"] = json!(provider);
        event["threadId"] = json!(self.target.thread);
        event["turnId"] = json!(self.turn_id);
        let credentials = self.credentials.lock().expect("turn credentials lock");
        let held: Vec<_> = credentials.iter().map(String::as_str).collect();
        self.conversations
            .writable
            .audit
            .thread_event(&self.target.thread, event.clone(), &held);
        self.conversations
            .app
            .workspace
            .publish_frame(state, "runtime", json!({ "event": event }));
    }
}

fn stopped_event(cost: Option<f64>) -> Value {
    json!({"type": "turn.completed", "ok": false, "stopReason": "interrupted", "cost": cost})
}
