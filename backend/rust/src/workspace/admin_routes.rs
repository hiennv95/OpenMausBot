use crate::desktop::Desktop;
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header::CACHE_CONTROL},
    response::{IntoResponse, Response},
    routing::any,
};
use omb_backend::announcements::{self, AnnouncementFeed, AnnouncementsState, PromptSwitches};
use omb_backend::caches::{self, CachesDecision};
use serde_json::json;
use std::sync::Arc;

pub(super) fn router(desktop: Arc<Desktop>) -> Router {
    Router::new()
        .route(caches::CACHES_PATH, any(caches_route))
        .route(caches::CACHES_CLEAR_PATH, any(caches_route))
        .route(announcements::ANNOUNCEMENTS_PATH, any(announcements_route))
        .with_state(desktop)
}

fn refused(desktop: &Desktop, headers: &HeaderMap, method: &Method) -> Option<Response> {
    let reading = method == Method::GET || method == Method::HEAD;
    let granted = if reading {
        desktop.authorize_read(headers).map(|_| ())
    } else {
        desktop.authorize_write(headers)
    };
    granted.err().map(crate::protocol::refusal_response)
}

fn answer(status: u16, body: serde_json::Value) -> Response {
    let mut response = (
        StatusCode::from_u16(status).expect("route status"),
        Json(body),
    )
        .into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, "no-store".parse().expect("header value"));
    response
}

async fn caches_route(
    State(desktop): State<Arc<Desktop>>,
    headers: HeaderMap,
    request: Request,
) -> Response {
    let (method, path) = (request.method(), request.uri().path());
    if let Some(refusal) = refused(&desktop, &headers, method) {
        return refusal;
    }
    match caches::standalone_decide(method.as_str(), path) {
        CachesDecision::Pass => answer(
            404,
            json!({ "error": format!("no route: {method} {path}") }),
        ),
        CachesDecision::GetReport | CachesDecision::PostClear => {
            unreachable!("the standalone cache sweeper is never available")
        }
    }
}

/// The announcement files are never fetched, so the answer is Node's disabled one.
async fn announcements_route(
    State(desktop): State<Arc<Desktop>>,
    headers: HeaderMap,
    request: Request,
) -> Response {
    let (method, path) = (request.method(), request.uri().path());
    if let Some(refusal) = refused(&desktop, &headers, method) {
        return refusal;
    }
    let state = AnnouncementsState {
        disabled: true,
        feed: AnnouncementFeed {
            updated_at: String::new(),
            cards: Vec::new(),
        },
        releases: Vec::new(),
        prompts: PromptSwitches {
            upgrade_cards: true,
            cloud_popup: true,
        },
        now_ms: 0,
    };
    let (status, body) = announcements::announcements_route(method.as_str(), path, &state)
        .expect("the announcements path is routed here");
    answer(status, body)
}
