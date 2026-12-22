use crate::desktop::Desktop;
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::any,
};
use omb_backend::caches::{self, CachesDecision};
use serde_json::json;
use std::sync::Arc;

pub(super) fn router(desktop: Arc<Desktop>) -> Router {
    Router::new()
        .route(caches::CACHES_PATH, any(caches_route))
        .route(caches::CACHES_CLEAR_PATH, any(caches_route))
        .with_state(desktop)
}

async fn caches_route(
    State(desktop): State<Arc<Desktop>>,
    headers: HeaderMap,
    request: Request,
) -> Response {
    let (method, path) = (request.method(), request.uri().path());
    let reading = method == Method::GET || method == Method::HEAD;
    let granted = if reading {
        desktop.authorize_read(&headers).map(|_| ())
    } else {
        desktop.authorize_write(&headers)
    };
    if let Err(refusal) = granted {
        return crate::protocol::refusal_response(refusal);
    }
    match caches::standalone_decide(method.as_str(), path) {
        CachesDecision::Pass => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("no route: {method} {path}") })),
        )
            .into_response(),
        CachesDecision::GetReport | CachesDecision::PostClear => {
            unreachable!("the standalone cache sweeper is never available")
        }
    }
}
