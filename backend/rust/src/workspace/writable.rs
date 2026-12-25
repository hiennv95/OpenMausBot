use super::history::{History, MessageWriter, search::SharedOwners};
use super::inbox::SharedInbox;
use super::projection::{self, SettledRows, StoredBots};
use super::snapshot_cache::limit_messages;
use super::{FixtureRouter, OrderedState, Workspace};
use crate::desktop::{FixturePeer, Refusal};
use axum::extract::DefaultBodyLimit;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{patch, post};
use axum::{Json, Router};
use omb_backend::registry::{BotReadChange, change_bot_thread_read, suggest_bot_thread_link};
use omb_backend::thread_link::ThreadLink;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::io;
use std::sync::Arc;
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

pub(super) mod bot_own;
mod branch;
pub(super) mod cloud_merge;
pub(super) mod draft_block;
mod model_pick;
mod notifications;
pub(super) mod reactions;
mod read_mark;
mod selection;
pub(super) mod task_create;
pub(super) mod task_fork;
mod task_title;
mod thread_metadata;

pub(super) use read_mark::failed;
#[cfg(feature = "contract-fixture")]
pub(super) use read_mark::wire_reply;

pub(super) const MAX_PENDING_WRITES: usize = 16;

/// A leased workspace this process may change: settled format-3 rows and its own
/// read-write `messages.db` connection. Writers serialize on the lease.
pub(super) struct WritableWorkspace {
    pub(super) audit: Arc<super::audit::Audit>,
    pub(super) lease: Arc<Mutex<WorkspaceLease>>,
    pub(super) messages: MessageWriter,
    pending: Arc<Semaphore>,
    stored: Option<std::sync::Mutex<StoredBots>>,
}

impl WritableWorkspace {
    pub(super) fn new(
        settled: SettledRows,
        messages: MessageWriter,
        lease: Arc<Mutex<WorkspaceLease>>,
        pending: Arc<Semaphore>,
        audit: Arc<super::audit::Audit>,
    ) -> Self {
        Self {
            audit,
            lease,
            messages,
            pending,
            stored: settled.into_stored().map(std::sync::Mutex::new),
        }
    }

    pub(super) fn stored(&self) -> Option<std::sync::MutexGuard<'_, StoredBots>> {
        self.stored
            .as_ref()
            .map(|stored| stored.lock().expect("stored bots lock"))
    }

    fn change_read(
        &self,
        lease: &WorkspaceLease,
        bot: &mut Value,
        thread: &str,
        change: BotReadChange<'_>,
    ) -> io::Result<bool> {
        let Some(mut stored) = self.stored() else {
            return apply_thread_read(lease, bot, thread, change);
        };
        let id = bot["id"].as_str().expect("projected bot").to_owned();
        let Some(next) = stored.reproject(&id, thread, |task| change.apply(task))? else {
            return Ok(false);
        };
        change_bot_thread_read(lease, &id, thread, change)?;
        stored.commit(next, false, bot);
        Ok(true)
    }

    pub(super) fn messages(&self) -> &MessageWriter {
        &self.messages
    }
}

/// Views served alongside the snapshot that a conversation edit must keep current.
#[derive(Clone, Default)]
pub(super) struct Followers {
    pub(super) inbox: Option<SharedInbox>,
    pub(super) search: Option<SharedOwners>,
}

impl Followers {
    fn seen(&self, lease: &WorkspaceLease, thread: &str) {
        if let Some(inbox) = &self.inbox
            && let Err(cause) = inbox.write().expect("inbox lock").seen(lease, thread)
        {
            eprintln!("place inbox: could not save the seen lines: {cause}");
        }
    }

    fn refresh_roster(&self, bots: &[Value], groups: &[Value]) {
        if let Some(inbox) = &self.inbox {
            inbox
                .write()
                .expect("inbox lock")
                .replace_roster(bots, groups);
        }
        if let Some(search) = &self.search {
            *search.write().expect("search owners lock") =
                super::history::search::ThreadOwners::from_roster(bots, groups);
        }
    }

    fn retitle(&self, bot: &str, thread: &str, title: &Value) {
        if let Some(inbox) = &self.inbox {
            inbox
                .write()
                .expect("inbox lock")
                .retitle(bot, thread, title);
        }
        if let Some(search) = &self.search {
            search
                .write()
                .expect("search owners lock")
                .retitle(bot, thread, title);
        }
    }
}

#[derive(Clone)]
pub(super) struct ConversationWrites {
    pub(super) app: FixtureRouter,
    pub(super) history: Arc<History>,
    pub(super) writable: Arc<WritableWorkspace>,
    followers: Followers,
    #[cfg(feature = "contract-fixture")]
    live: Option<Arc<super::fixture_turn::TurnSlot>>,
}

/// What a send needs to write, without the app a conversation write also holds: the workspace keeps this, so it must not own the workspace.
#[derive(Clone)]
pub(super) struct CloudWrites {
    pub(super) history: Arc<History>,
    pub(super) writable: Arc<WritableWorkspace>,
    followers: Followers,
}

impl CloudWrites {
    pub(super) fn refresh_roster(&self, bots: &[Value], groups: &[Value]) {
        self.followers.refresh_roster(bots, groups);
    }

    pub(super) fn slot(&self) -> Option<OwnedSemaphorePermit> {
        self.writable.pending.clone().try_acquire_owned().ok()
    }
}

impl ConversationWrites {
    pub(super) fn cloud(&self) -> CloudWrites {
        CloudWrites {
            history: self.history.clone(),
            writable: self.writable.clone(),
            followers: self.followers.clone(),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Gate {
    Write,
    ReadMark,
}

impl ConversationWrites {
    fn refresh_inbox(&self, bots: &[Value], groups: &[Value]) {
        if let Some(inbox) = &self.followers.inbox {
            inbox
                .write()
                .expect("inbox lock")
                .replace_roster(bots, groups);
        }
    }

    pub(super) fn register_bot(&self, record: &Value, bots: &[Value], groups: &[Value]) {
        self.refresh_inbox(bots, groups);
        if let Some(search) = &self.followers.search {
            search
                .write()
                .expect("search owners lock")
                .add_personal_bot(record);
        }
    }

    pub(super) fn refresh_roster(&self, bots: &[Value], groups: &[Value]) {
        self.followers.refresh_roster(bots, groups);
    }
    pub(super) fn new(
        app: FixtureRouter,
        history: Arc<History>,
        writable: Arc<WritableWorkspace>,
        followers: Followers,
    ) -> Self {
        Self {
            app,
            history,
            writable,
            followers,
            #[cfg(feature = "contract-fixture")]
            live: None,
        }
    }

    #[cfg(feature = "contract-fixture")]
    pub(super) fn sharing_turns(mut self, live: Arc<super::fixture_turn::TurnSlot>) -> Self {
        self.live = Some(live);
        self
    }

    pub(super) fn peer(
        &self,
        headers: &HeaderMap,
        companion: bool,
    ) -> Result<FixturePeer, Refusal> {
        if companion {
            Ok(FixturePeer::Companion)
        } else {
            self.app.desktop.authorize_fixture_mutation(headers)
        }
    }

    pub(super) fn slot(&self) -> Option<OwnedSemaphorePermit> {
        self.writable.pending.clone().try_acquire_owned().ok()
    }

    pub(super) fn with_lease<T>(
        &self,
        gate: Gate,
        write: impl FnOnce(&WorkspaceLease) -> T,
    ) -> Option<T> {
        #[cfg(feature = "contract-fixture")]
        if let Some(live) = &self.live {
            return match gate {
                Gate::Write => live.with_write_lease(&self.writable.lease, write),
                Gate::ReadMark => live.with_read_mark_lease(&self.writable.lease, write),
            };
        }
        let _ = gate;
        Some(write(&self.writable.lease.blocking_lock()))
    }
}

pub(super) fn publish_thread_activity_read_state(
    workspace: &Workspace,
    state: &mut OrderedState,
    lease: &WorkspaceLease,
    bot_id: &str,
    thread: &str,
    change: BotReadChange<'_>,
    writable: Option<&WritableWorkspace>,
) {
    let Some(bot) = state.snapshot["bots"]
        .as_array_mut()
        .expect("projected bots")
        .iter_mut()
        .find(|bot| bot["id"] == bot_id)
    else {
        return;
    };
    match apply_thread_read(lease, bot, thread, change) {
        Ok(true) => {
            if let Some(mut stored) = writable.and_then(WritableWorkspace::stored) {
                stored.apply_thread_read(bot_id, thread, change);
            }
            let visible = settings(bot);
            workspace.publish(state, visible);
        }
        Ok(false) => (),
        Err(cause) => eprintln!("thread read state could not be saved: {cause}"),
    }
}

pub(super) fn apply_thread_read(
    lease: &WorkspaceLease,
    bot: &mut Value,
    thread: &str,
    change: BotReadChange<'_>,
) -> io::Result<bool> {
    let bot_id = bot["id"].as_str().expect("projected bot").to_owned();
    let tasks = bot["tasks"].as_array_mut().expect("projected tasks");
    let Some(task) = tasks.iter_mut().find(|task| task["threadId"] == thread) else {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no such task"));
    };
    let record = task.as_object_mut().expect("projected task");
    let mut replacement = record.clone();
    if !change.apply(&mut replacement) {
        return Ok(false);
    }
    change_bot_thread_read(lease, &bot_id, thread, change)?;
    *record = replacement;
    bot["unread"] = json!(tasks.iter().any(projection::counts_as_unread));
    Ok(true)
}

pub(super) fn publish_read_notifications(
    workspace: &Workspace,
    state: &mut OrderedState,
    messages: &MessageWriter,
    lease: &WorkspaceLease,
    thread: &str,
) -> io::Result<()> {
    let ids = messages.read_thread_notifications(lease, thread)?;
    if !ids.is_empty() {
        workspace.publish_frame(
            state,
            "notifications.read",
            json!({ "threadId": thread, "ids": ids }),
        );
    }
    Ok(())
}

/// Publishes a stored task edit as the store's change frames: the edited task alone
/// for thread listeners, the whole bot for the others.
pub(super) fn publish_task_change(
    workspace: &Workspace,
    state: &mut OrderedState,
    whole: &Value,
    thread: &str,
) {
    let mut changed = whole.clone();
    let task = whole["tasks"]
        .as_array()
        .expect("projected tasks")
        .iter()
        .find(|task| task["threadId"] == thread)
        .cloned()
        .expect("edited task");
    changed["tasks"] = json!([task]);
    workspace.publish_thread_change(state, changed, whole.clone());
}

pub(super) fn publish_suggested_link(
    workspace: &Workspace,
    state: &mut OrderedState,
    lease: &WorkspaceLease,
    bot_id: &str,
    thread: &str,
    suggestion: &ThreadLink,
) -> bool {
    let Some(bot) = state.snapshot["bots"]
        .as_array_mut()
        .expect("projected bots")
        .iter_mut()
        .find(|bot| bot["id"] == bot_id)
    else {
        return false;
    };
    let Some((index, task)) = bot["tasks"]
        .as_array_mut()
        .expect("projected tasks")
        .iter_mut()
        .enumerate()
        .find(|(_, task)| task["threadId"] == thread)
    else {
        return false;
    };
    let task = task.as_object_mut().expect("projected task");
    if !suggestion.can_suggest(task) {
        return false;
    }
    match suggest_bot_thread_link(lease, bot_id, thread, suggestion) {
        Ok(true) => {
            suggestion.suggest(task);
        }
        Ok(false) => return false,
        Err(cause) => {
            eprintln!("conversation link suggestion failed: {cause}");
            return false;
        }
    }
    let whole = settings(bot);
    let mut changed = whole.clone();
    changed["tasks"] = json!([whole["tasks"][index].clone()]);
    workspace.publish_thread_change(state, changed, whole);
    true
}

pub(in crate::workspace) fn settings(bot: &Value) -> Value {
    let mut shown = limit_messages(bot, 0);
    let fields = shown.as_object_mut().expect("projected bot");
    for field in ["messages", "hasMore", "activeLeafId"] {
        fields.remove(field);
    }
    shown
}

pub(super) fn unpinned_client_refusal(peer: &FixturePeer, task_count: usize) -> Option<Response> {
    (matches!(peer, FixturePeer::Companion) && task_count > 1).then(|| {
        error(
            StatusCode::CONFLICT,
            "This bot has more than one thread. Update the OpenMausBot app on this device, then choose a thread and try again.",
        )
    })
}

pub(super) fn is_task_id(thread: &str) -> bool {
    !thread.is_empty()
        && thread
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

pub(super) fn error(status: StatusCode, message: &'static str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

pub(super) fn publish_selected_branch(
    workspace: &Workspace,
    state: &mut OrderedState,
    bot_id: &str,
    thread: &str,
    leaf: &str,
) {
    let bot = state.snapshot["bots"]
        .as_array_mut()
        .expect("projected bots")
        .iter_mut()
        .find(|bot| bot["id"] == bot_id)
        .expect("saved branch bot");
    let index = bot["tasks"]
        .as_array()
        .expect("projected tasks")
        .iter()
        .position(|task| task["threadId"] == thread)
        .expect("saved branch task");
    bot["tasks"][index]["rewound"] = Value::Bool(true);
    if bot["threadId"] == thread {
        bot["activeLeafId"] = json!(leaf);
        projection::mirror_active_task(bot);
    }
    let whole = settings(bot);
    let mut changed = whole.clone();
    changed["tasks"] = json!([whole["tasks"][index].clone()]);
    let event = json!({ "threadId": thread, "activeLeafId": leaf });
    workspace.publish_frame_to(state, "thread", event.clone(), Some(event));
    workspace.publish_thread_change(state, changed, whole);
}

pub(super) fn router(writes: ConversationWrites) -> Router {
    routes().with_state(writes)
}

pub(super) fn thread_router(writes: ConversationWrites) -> Router {
    thread_routes().with_state(writes)
}

pub(super) fn routes<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
    ConversationWrites: axum::extract::FromRef<S>,
{
    thread_routes()
        .route(
            "/api/bots/{id}/active-branch",
            post(branch::select).layer(DefaultBodyLimit::max(8192)),
        )
        .route("/api/notifications/read-all", post(notifications::read_all))
        .route("/api/notifications/clear", post(notifications::clear))
        .route(
            "/api/notifications/{id}/read",
            post(notifications::read_one),
        )
}

fn thread_routes<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
    ConversationWrites: axum::extract::FromRef<S>,
{
    Router::new()
        .route(
            "/api/bots/{id}/model",
            patch(model_pick::switch).layer(DefaultBodyLimit::max(8192)),
        )
        .route(
            "/api/bots/{id}/read",
            post(read_mark::mark).layer(DefaultBodyLimit::max(8192)),
        )
        .route(
            "/api/bots/{id}/tasks/{thread}",
            patch(thread_metadata::patch)
                .post(selection::switch)
                .layer(DefaultBodyLimit::max(8192)),
        )
        .route(
            "/api/bots/{id}/tasks/{thread}/title",
            post(task_title::regenerate),
        )
}
