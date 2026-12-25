use super::{FixtureRouter, folder, projection, writable::ConversationWrites};
use axum::extract::DefaultBodyLimit;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::json;
use std::sync::Arc;
use tokio::sync::{Mutex, Semaphore};

mod bot_files;
mod github_link;
mod import_source;
mod teams_import;
mod template;
mod template_export;
mod template_files;

#[derive(Clone)]
struct ShareWrites {
    app: FixtureRouter,
    lease: Arc<Mutex<WorkspaceLease>>,
    pending: Arc<Semaphore>,
    conversations: Option<ConversationWrites>,
}

fn error(status: StatusCode, message: &'static str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

pub(super) fn router(
    app: FixtureRouter,
    lease: Arc<Mutex<WorkspaceLease>>,
    pending: Arc<Semaphore>,
    conversations: Option<ConversationWrites>,
) -> Router {
    Router::new()
        .route("/api/share/import", post(template::install))
        .route("/api/teams/import", post(teams_import::import))
        .route(
            "/api/share/export",
            post(template_export::create).layer(DefaultBodyLimit::max(8192)),
        )
        .route(
            "/api/share/{id}",
            get(template_export::details).delete(template_export::delete),
        )
        .route("/api/share/{id}/download", get(template_export::download))
        .route(
            "/api/share/{id}/save",
            post(template_export::save).layer(DefaultBodyLimit::max(8192)),
        )
        .with_state(ShareWrites {
            app,
            lease,
            pending,
            conversations,
        })
}

pub(super) fn preview_router(desktop: Arc<crate::desktop::Desktop>) -> Router {
    Router::new()
        .route("/api/share/import", post(template::preview_only))
        .with_state(desktop)
}
