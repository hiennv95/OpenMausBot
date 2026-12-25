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

#[derive(Clone)]
struct Shell {
    desktop: Arc<Desktop>,
    directory: PathBuf,
}

pub(super) fn router(desktop: Arc<Desktop>, directory: PathBuf) -> Router {
    let reads: [(&str, Body); 7] = [
        ("/api/brand", |shell| {
            let configured = std::env::var("OMB_BRAND_FILE").ok();
            omb_backend::brand::brand_status(&omb_backend::brand::brand_file(
                &shell.directory,
                configured.as_deref(),
            ))
        }),
        (
            "/api/app-triggers",
            |_| json!({ "triggers": [], "attempts": [], "service": { "available": false, "reason": "unavailable" } }),
        ),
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
