use super::turn_text::parse_send_id;
use super::writable::{
    self, ConversationWrites, Followers, WritableWorkspace, apply_thread_read,
    publish_read_notifications, settings,
};
use super::{FixtureRouter, audit, compat, fixture_turn, history, owned_read_router, projection};
use crate::desktop::Desktop;
use axum::extract::{DefaultBodyLimit, FromRef};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use omb_backend::registry::recover_pending_bot_append;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::json;
use std::io;
use std::path::Path as FsPath;
use std::sync::Arc;
use tokio::sync::{Mutex, Semaphore, watch};

use super::attachments;
use super::bot_api;
use super::folder;
#[cfg(feature = "contract-fixture")]
mod presence;
mod room_tasks;
mod selection;
mod template;
mod template_export;
mod template_files;
mod thread_read;

#[derive(Clone)]
struct TaskWrites {
    app: FixtureRouter,
    lease: Arc<Mutex<WorkspaceLease>>,
    pending: Arc<Semaphore>,
    live: Arc<fixture_turn::TurnSlot>,
    conversation: ConversationWrites,
}

impl FromRef<TaskWrites> for ConversationWrites {
    fn from_ref(writes: &TaskWrites) -> Self {
        writes.conversation.clone()
    }
}

fn invalid_send_id() -> Response {
    error(
        StatusCode::BAD_REQUEST,
        "sendId must be a client-generated id",
    )
}

pub(super) use super::writable::publish_selected_branch;

pub(super) use super::writable::publish_suggested_link;

fn error(status: StatusCode, message: &'static str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

pub(super) fn router(
    desktop: Arc<Desktop>,
    dir: &FsPath,
    stopping: watch::Receiver<()>,
) -> io::Result<Router> {
    let mut lease = WorkspaceLease::acquire(dir)?;
    recover_pending_bot_append(&mut lease)?;
    let history = Arc::new(history::History::open(&lease)?);
    let (mut fixture, mut settled) = projection::load(&lease, &history)?;
    let bots = fixture.snapshot["bots"].as_array().expect("projected bots");
    let recovered_bots = history.recover_interrupted_work(&lease, |owner, thread| {
        use history::QueueRecovery;
        match projection::owned_task(bots, owner, thread) {
            None => QueueRecovery::MissingThread,
            Some(task) if task["botApi"] == true => QueueRecovery::KeepForNode,
            Some(_) => QueueRecovery::LocalTurn,
        }
    })?;
    let groups = fixture.snapshot["groups"]
        .as_array()
        .expect("projected rooms");
    let recovered_rooms = history.recover_room_steers(&lease, |owner, thread| {
        groups.iter().any(|group| {
            group["id"] == owner
                && group["tasks"]
                    .as_array()
                    .expect("projected room tasks")
                    .iter()
                    .any(|task| task["threadId"] == thread)
        })
    })?;
    if recovered_bots || recovered_rooms {
        (fixture, settled) = projection::load(&lease, &history)?;
    }
    let audit = Arc::new(audit::Audit::open(&lease)?);
    let messages = history::MessageWriter::open(&settled, &lease)?;
    let lease = Arc::new(Mutex::new(lease));
    audit.start_retention(&lease, stopping.clone());
    let (app, reads) =
        owned_read_router(desktop, stopping, fixture, history.clone(), lease.clone());
    let pending = Arc::new(Semaphore::new(writable::MAX_PENDING_WRITES));
    let live = Arc::new(fixture_turn::TurnSlot::default());
    let conversation = ConversationWrites::new(
        app.clone(),
        history.clone(),
        Arc::new(WritableWorkspace::new(
            settled,
            messages,
            lease.clone(),
            pending.clone(),
            audit.clone(),
        )),
        Followers::default(),
    )
    .sharing_turns(live.clone());
    let uploads = attachments::router(app.desktop.clone(), dir, history.clone(), lease.clone());
    let routes = reads
        .merge(uploads)
        .merge(audit::decision_router(app.desktop.clone(), audit.clone()))
        .merge(bot_api::router(
            app.clone(),
            audit.clone(),
            lease.clone(),
            pending.clone(),
        ))
        .merge(compat::router(compat::Compat::new(
            app.clone(),
            dir.to_path_buf(),
            lease.clone(),
            history.clone(),
        )))
        .merge(fixture_turn::router(
            app.clone(),
            audit.clone(),
            lease.clone(),
            pending.clone(),
            history,
            live.clone(),
        )?);
    let routes = routes.merge(
        writable::routes()
            .route(
                "/api/bots/{id}",
                patch(thread_read::patch_bot).layer(DefaultBodyLimit::max(8192)),
            )
            .route(
                "/api/groups/{id}/tasks",
                post(room_tasks::create).layer(DefaultBodyLimit::max(8192)),
            )
            .route("/api/groups/{id}/tasks/{thread}", post(room_tasks::switch))
            .route("/api/share/import", post(template::install))
            .route(
                "/api/share/export",
                post(template_export::create).layer(DefaultBodyLimit::max(8192)),
            )
            .route("/api/share/{id}", get(template_export::details))
            .route("/api/share/{id}/download", get(template_export::download))
            .route(
                "/api/share/{id}/save",
                post(template_export::save).layer(DefaultBodyLimit::max(8192)),
            )
            .route(
                "/api/bots/{id}/tasks",
                post(writable::task_create::create)
                    .layer(DefaultBodyLimit::max(writable::task_create::BODY_LIMIT)),
            )
            .with_state(TaskWrites {
                app: app.clone(),
                lease,
                pending,
                live,
                conversation,
            }),
    );
    #[cfg(feature = "contract-fixture")]
    let routes = routes.merge(presence::router(app, dir));
    Ok(routes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn id(len: usize) -> Value {
        Value::String("a".repeat(len))
    }

    #[test]
    fn send_id_validation_matches_the_differential_matrix() {
        assert!(parse_send_id(None).unwrap().is_none());
        for len in [16, 32, 80] {
            assert_eq!(
                parse_send_id(Some(id(len))).unwrap().unwrap().as_str(),
                "a".repeat(len)
            );
        }
        // The differential rejects explicit null, non-strings, and lengths
        // outside 16..=80 with the same 400 on both backends.
        assert!(parse_send_id(Some(Value::Null)).is_err());
        assert!(parse_send_id(Some(Value::Bool(false))).is_err());
        assert!(parse_send_id(Some(id(15))).is_err());
        assert!(parse_send_id(Some(id(81))).is_err());
        assert!(parse_send_id(Some(Value::String("too-short".into()))).is_err());
        assert!(parse_send_id(Some(Value::String("has space in it ok!!".into()))).is_err());
    }
}
