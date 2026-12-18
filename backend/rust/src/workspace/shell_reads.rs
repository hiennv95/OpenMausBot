use crate::desktop::Desktop;
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderMap, header::CACHE_CONTROL},
    response::IntoResponse,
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
    let reads: [(&str, Body); 14] = [
        (
            "/api/routines",
            |_| json!({ "routines": [], "runs": [], "runLimits": { "runMinutes": 180, "goalMinutes": 720 } }),
        ),
        (
            "/api/webhooks",
            |_| json!({ "webhooks": [], "attempts": [], "ingress": { "available": false } }),
        ),
        ("/api/brand", |shell| {
            json!({
                "brand": { "name": "OpenMausBot" }, "source": "default",
                "file": shell.directory.join("brand.json"),
            })
        }),
        (
            "/api/themes/active",
            |_| json!({ "id": null, "theme": null }),
        ),
        (
            "/api/announcements",
            |_| json!({ "cards": [], "disabled": true }),
        ),
        (
            "/api/app-triggers",
            |_| json!({ "triggers": [], "attempts": [], "service": { "available": false, "reason": "unavailable" } }),
        ),
        (
            "/api/connectors/connected",
            |_| json!({ "configured": false, "credentialStore": "ok", "services": {} }),
        ),
        ("/api/connectors/catalog", |_| {
            serde_json::from_str(CATALOG).expect("bundled connector catalog")
        }),
        ("/api/published-apps", |_| json!({ "apps": [] })),
        ("/api/phones", |_| json!({ "phones": [] })),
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
