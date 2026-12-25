use crate::desktop::Desktop;
use axum::{
    Json, Router,
    extract::{Extension, Request, State},
    http::{HeaderMap, header::CACHE_CONTROL},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

type Body = fn(&Shell) -> Value;

const CATALOG: &str = include_str!("shell_reads/connectors-catalog.json");

#[derive(Clone)]
struct Shell {
    desktop: Arc<Desktop>,
    directory: PathBuf,
}

pub(super) fn router(desktop: Arc<Desktop>, directory: PathBuf) -> Router {
    let reads: [(&str, Body); 8] = [
        ("/api/brand", |shell| {
            let configured = std::env::var("OMB_BRAND_FILE").ok();
            omb_backend::brand::brand_status(&omb_backend::brand::brand_file(
                &shell.directory,
                configured.as_deref(),
            ))
        }),
        (
            "/api/connectors/connected",
            |_| json!({ "configured": false, "credentialStore": "ok", "services": {} }),
        ),
        ("/api/connectors/catalog", |_| {
            serde_json::from_str(CATALOG).expect("bundled connector catalog")
        }),
        ("/api/published-apps", |_| json!({ "apps": [] })),
        (
            "/api/setup-import",
            |_| json!({ "skills": [], "tools": [] }),
        ),
        ("/api/live/call", |_| json!({ "call": null })),
        ("/api/auth/extension-login", |_| json!({ "requests": [] })),
        ("/api/auth/cli-login", |_| json!({ "requests": [] })),
    ];
    let shell = Shell { desktop, directory };
    let mut routes = Router::new();
    for (path, body) in reads {
        routes = routes.route(
            path,
            get(
                move |State(shell): State<Shell>, headers: HeaderMap, _: Request| async move {
                    match shell.desktop.authorize_read(&headers) {
                        Ok(_) => {
                            let mut response = Json(body(&shell)).into_response();
                            response
                                .headers_mut()
                                .insert(CACHE_CONTROL, "no-store".parse().expect("header value"));
                            response
                        }
                        Err(refusal) => crate::protocol::refusal_response(refusal),
                    }
                },
            ),
        );
    }
    routes.with_state(shell)
}

/// With no connected-apps service there is no app automation to list. A client route in pinned Node, which a paired
/// phone and every signed-in session may read.
pub(super) fn app_triggers(desktop: Arc<Desktop>) -> Router {
    Router::new()
        .route("/api/app-triggers", get(list_app_triggers))
        .with_state(desktop)
}

async fn list_app_triggers(
    State(desktop): State<Arc<Desktop>>,
    headers: HeaderMap,
    companion: Option<Extension<super::CompanionRead>>,
) -> Response {
    match super::workspace_grant(&desktop, &headers, false, companion) {
        Ok(grant) => {
            let mut response = Json(json!({ "triggers": [], "attempts": [], "service": { "available": false, "reason": "unavailable" } })).into_response();
            response
                .headers_mut()
                .insert(CACHE_CONTROL, "no-store".parse().expect("header value"));
            grant.response(response)
        }
        Err(refusal) => *refusal,
    }
}
