//! The check the Team Cloud routes and the room routes share: a caller pinned Node's `resolveRequestAuth` refuses never
//! reaches them. Kept as `wired/gate.rs` has it, which this module cannot reach.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::Method;
use axum::middleware::Next;
use axum::response::Response;
#[cfg(feature = "companion-direct")]
use omb_backend::companion::direct::origin::{CompanionRead, CompanionRoomTask};

use crate::desktop::{Desktop, FixturePeer, Refusal};

#[derive(Clone, Copy)]
pub(super) enum Scope {
    Admin,
    Client,
}

/// Pinned Node's `requiredScope` for a route, and whether `companion/src/routes.ts` lets a paired phone through to it.
pub(super) type Rule = fn(&Method, &str) -> (Scope, bool);

#[derive(Clone)]
pub(super) struct Gate {
    pub(super) desktop: Arc<Desktop>,
    pub(super) rule: Rule,
}

pub(super) async fn gate(
    State(gate): State<Gate>,
    #[cfg_attr(not(feature = "companion-direct"), allow(unused_mut))] mut request: Request,
    next: Next,
) -> Response {
    let (needed, companion_may) = (gate.rule)(request.method(), request.uri().path());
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
    #[cfg(feature = "companion-direct")]
    if request.extensions().get::<CompanionRead>().is_some()
        || request.extensions().get::<CompanionRoomTask>().is_some()
    {
        return if companion_may {
            request.headers_mut().insert(
                "x-openmausbot-companion",
                axum::http::HeaderValue::from_static("1"),
            );
            next.run(request).await
        } else {
            refuse(Refusal::InvalidCompanion)
        };
    }
    let mut renewal = None;
    if let Some(sessions) = gate.desktop.session_authority() {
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
            gate.desktop.authorize_fixture_mutation(headers)
        } else {
            gate.desktop.authorize_fixture_read(headers)
        };
        match peer {
            Err(refusal) => return refuse(refusal),
            Ok(FixturePeer::Companion) if !companion_may => {
                return refuse(Refusal::InvalidCompanion);
            }
            Ok(_) => {}
        }
    }
    let mut response = next.run(request).await;
    if let Some(grant) = renewal {
        grant.apply_renewal(&mut response);
    }
    response
}
