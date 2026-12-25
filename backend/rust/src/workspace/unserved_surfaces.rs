use super::extension_login::authorize;
use crate::desktop::Desktop;
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use serde_json::json;
use std::sync::Arc;

const UNSERVED: &str = "This is not available on this server yet. Nothing was changed.";

/// Pages, apps, extension, browser and computer routes pinned Node serves and this server does not: a caller the
/// workspace gate lets through gets 501, never data and never a change; any other caller is refused as for every route.
pub(super) fn router(desktop: Arc<Desktop>) -> Router {
    let mut routes = Router::new();
    for path in [
        "/api/local-apps",
        "/api/local-apps/{id}",
        "/api/local-apps/{id}/app",
        "/api/threads/{id}/messages/{message_id}/app",
        "/api/threads/{id}/messages/{message_id}/app/download",
        "/api/bots/{id}/apps/{message_id}/{action}",
        "/api/published-apps/framing",
        "/api/published-apps/delete",
        "/api/home-widgets",
        "/api/home-widgets/{id}",
        "/api/connectors/suggestions",
        "/api/connectors/suggestions/pick",
        "/api/web-panels/framing",
        "/api/browser/extension-link",
        "/api/browser/extension-link/ticket",
        "/api/computers/boxes",
        "/api/computers/vps",
        "/api/computers/frames",
        "/api/computers/browsing",
        "/api/computers/usage",
        "/api/computers/journal",
        "/api/team-computers",
        "/api/team-computers/{*rest}",
        "/api/local-computer",
        "/api/local-computer/{*rest}",
        "/api/bots/{id}/local-computer",
        "/api/bots/{id}/local-computer/{*rest}",
        "/api/bots/{id}/computer/{*rest}",
        "/api/bots/{id}/browser/{*rest}",
        "/api/bots/{id}/browser-sign-ins/{action}",
        "/api/browser-sites",
        "/api/browser-sites/sign-out",
        "/api/desktop-viewer/{*rest}",
        "/api/desktop/shared-computer-control",
        "/api/usb-phones",
        "/api/usb-phones/{serial}/stream",
        "/api/threads/{id}/evidence",
        "/api/threads/{id}/evidence.tar",
        "/api/threads/{id}/evidence/{run}/{step}",
        "/pair/extension",
    ] {
        routes = routes.route(path, any(serve));
    }
    routes.with_state(desktop)
}

async fn serve(State(desktop): State<Arc<Desktop>>, request: Request) -> Response {
    // Pinned Node answers a browser-link socket from any origin but MausBot's before it looks at who signed in.
    if request.uri().path() == "/api/browser/extension-link"
        && !request
            .headers()
            .get(header::ORIGIN)
            .and_then(|origin| origin.to_str().ok())
            .map(str::to_lowercase)
            .is_some_and(|origin| crate::environment::extension_origins().contains(&origin))
    {
        return (
            StatusCode::FORBIDDEN,
            [
                (header::CACHE_CONTROL, "no-store"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            Json(json!({ "code": "browser_link_origin", "error": "only MausBot, the Chrome extension, opens a browser link" })),
        )
            .into_response();
    }
    // The one-click page answers before any sign-in, as in pinned Node; it opens no session here.
    let public = request.uri().path() == "/pair/extension";
    match authorize(&desktop, &request, !client_may(&request)) {
        Err(refusal) if !public => refusal,
        _ => (
            StatusCode::NOT_IMPLEMENTED,
            [
                (header::CACHE_CONTROL, "no-store"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            Json(json!({ "error": UNSERVED })),
        )
            .into_response(),
    }
}

/// The routes pinned Node's `CLIENT_ALLOW` opens to a chat-only device; every other one needs the admin scope.
fn client_may(request: &Request) -> bool {
    let (method, path) = (request.method().as_str(), request.uri().path());
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (method, segments.as_slice()) {
        (
            "GET",
            ["api", "threads", _, "messages", _, "app"]
            | ["api", "threads", _, "messages", _, "app", "download"],
        ) => true,
        (
            "GET",
            ["api", "threads", _, "evidence" | "evidence.tar"]
            | ["api", "threads", _, "evidence", _, _],
        ) => true,
        ("POST", ["api", "bots", _, "apps", _, "rpc" | "context"]) => true,
        ("GET", ["api", "home-widgets"]) | ("DELETE", ["api", "home-widgets", _]) => true,
        ("GET", ["api", "published-apps", "framing"])
        | ("POST", ["api", "published-apps", "delete"]) => true,
        ("GET" | "POST", ["api", "local-apps"]) => true,
        ("GET" | "PATCH" | "DELETE", ["api", "local-apps", _])
        | ("GET", ["api", "local-apps", _, "app"]) => true,
        (
            "GET",
            ["api", "bots", _, "browser", "live" | "stream"]
            | ["api", "bots", _, "browser", "download", _],
        )
        | ("POST", ["api", "bots", _, "browser", "action" | "upload"]) => true,
        _ => false,
    }
}
