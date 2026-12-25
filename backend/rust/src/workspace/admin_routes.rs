use super::{CompanionRead, ReadGrant, workspace_grant};
use crate::desktop::Desktop;
use axum::{
    Extension, Json, Router,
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

/// A read of the one public feed is in the client scope's list, so a paired phone and any signed-in page read
/// it as the desktop does.
fn reader(
    desktop: &Desktop,
    headers: &HeaderMap,
    companion: Option<Extension<CompanionRead>>,
) -> Result<ReadGrant, Box<Response>> {
    let grant = workspace_grant(desktop, headers, false, companion)?;
    if let ReadGrant::Session(session) = &grant {
        session.require_client()?;
    }
    Ok(grant)
}

/// The announcement files are never fetched, so the answer is Node's disabled one.
async fn announcements_route(
    State(desktop): State<Arc<Desktop>>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    request: Request,
) -> Response {
    let (method, path) = (request.method(), request.uri().path());
    let grant = if method == Method::GET || method == Method::HEAD {
        match reader(&desktop, &headers, companion) {
            Ok(grant) => grant,
            Err(refusal) => return *refusal,
        }
    } else if companion.is_some() {
        return answer(405, json!({ "error": "Use GET." }));
    } else {
        if let Some(refusal) = refused(&desktop, &headers, method) {
            return refusal;
        }
        ReadGrant::Owner
    };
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
    grant.response(answer(status, body))
}
