//! The Team Cloud's board and conversation sharing, which pinned Node mounts only on a Team Cloud (`routes/board.ts`,
//! `routes/conversation-share.ts`). A desktop server answers them as an unknown route or as the share route's plain
//! "not found", to every caller Node lets that far.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use omb_backend::companion::direct::origin::CompanionRead;
use serde_json::json;

use crate::desktop::{Desktop, FixturePeer, Refusal};

#[derive(Clone, Copy)]
enum Scope {
    Admin,
    Client,
}

fn word(text: &str, max: usize) -> bool {
    !text.is_empty()
        && text.len() <= max
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

enum Class {
    Board,
    Share,
}

/// The share route's own ids hold up to 128 characters; the scope rule's hold any number.
fn classify(path: &str, longest: usize) -> Class {
    let share = path.strip_prefix("/api/bots/").and_then(|rest| {
        let (bot, rest) = rest.split_once("/tasks/")?;
        let thread = rest.strip_suffix("/share")?;
        (word(bot, longest) && word(thread, longest)).then_some(())
    });
    if share.is_some() {
        Class::Share
    } else {
        Class::Board
    }
}

/// Pinned Node's `requiredScope` for these routes; the companion reaches none of them.
fn scope(method: &Method, path: &str) -> Scope {
    let client = match classify(path, usize::MAX) {
        Class::Share => matches!(*method, Method::GET | Method::POST),
        Class::Board => match path {
            "/api/board" | "/api/board/people" => *method == Method::GET,
            "/api/board/items" => *method == Method::POST,
            _ => {
                path.strip_prefix("/api/board/items/")
                    .is_some_and(|id| word(id, usize::MAX))
                    && matches!(*method, Method::PATCH | Method::DELETE)
            }
        },
    };
    if client { Scope::Client } else { Scope::Admin }
}

fn reply(status: StatusCode, body: serde_json::Value) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body.to_string(),
    )
        .into_response()
}

async fn serve(request: Request) -> Response {
    let (method, path) = (request.method(), request.uri().path());
    match classify(path, 128) {
        Class::Share => reply(StatusCode::NOT_FOUND, json!({ "error": "not found" })),
        Class::Board => reply(
            StatusCode::NOT_FOUND,
            json!({ "error": format!("no route: {method} {path}") }),
        ),
    }
}

/// Security invariant: the routes behind this check no session of their own; a caller Node's `resolveRequestAuth`
/// refuses never reaches them. Kept as `wired/gate.rs` has it.
async fn gate(State(desktop): State<Arc<Desktop>>, request: Request, next: Next) -> Response {
    let needed = scope(request.method(), request.uri().path());
    let write = !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    let plain;
    let headers = if request
        .headers()
        .contains_key("x-openmausbot-companion-auth")
    {
        request.headers()
    } else {
        let mut stripped = request.headers().clone();
        for name in ["x-openmausbot-companion", "x-openmausbot-companion-device"] {
            stripped.remove(name);
        }
        plain = stripped;
        &plain
    };
    let refuse = |refusal| crate::protocol::refusal_response(refusal);
    if request.extensions().get::<CompanionRead>().is_some() {
        return refuse(Refusal::InvalidCompanion);
    }
    let mut renewal = None;
    if let Some(sessions) = desktop.session_authority() {
        match sessions.read_workspace_session(headers, matches!(needed, Scope::Admin)) {
            Err(response) => return *response,
            Ok(Some(grant)) => {
                if write && let Err(response) = grant.require_own_page(headers) {
                    return *response;
                }
                renewal = Some(grant);
            }
            Ok(None) => {}
        }
    }
    if renewal.is_none() {
        let peer = if write {
            desktop.authorize_fixture_mutation(headers)
        } else {
            desktop.authorize_fixture_read(headers)
        };
        match peer {
            Err(refusal) => return refuse(refusal),
            Ok(FixturePeer::Companion) => return refuse(Refusal::InvalidCompanion),
            Ok(_) => {}
        }
    }
    let mut response = next.run(request).await;
    if let Some(grant) = renewal {
        grant.apply_renewal(&mut response);
    }
    response
}

pub(super) fn router(desktop: Arc<Desktop>) -> Router {
    Router::new()
        .route("/api/board", any(serve))
        .route("/api/board/", any(serve))
        .route("/api/board/{*rest}", any(serve))
        .route("/api/bots/{id}/tasks/{thread}/share", any(serve))
        .layer(axum::middleware::from_fn_with_state(desktop, gate))
}
