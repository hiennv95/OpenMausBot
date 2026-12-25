use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method};
use axum::middleware::Next;
use axum::response::Response;
use omb_backend::companion::direct::origin::CompanionRead;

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

/// Security invariant: the routes behind this check no session; a caller Node's `resolveRequestAuth` refuses never
/// reaches them. A bot link's sign-in is refused before it (`link_guard`), a frozen or restoring server before that.
pub(super) async fn gate(State(gate): State<Gate>, mut request: Request, next: Next) -> Response {
    let (scope, companion_may) = (gate.rule)(request.method(), request.uri().path());
    let write = !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    // Pinned Node reads the companion headers only beside the companion's own token.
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
        return if companion_may {
            request
                .headers_mut()
                .insert("x-openmausbot-companion", HeaderValue::from_static("1"));
            next.run(request).await
        } else {
            refuse(Refusal::InvalidCompanion)
        };
    }
    let mut renewal = None;
    let mut caller = None;
    if let Some(sessions) = gate.desktop.session_authority() {
        match sessions.read_workspace_session(headers, matches!(scope, Scope::Admin)) {
            Err(response) => return *response,
            Ok(Some(grant)) => {
                if write && let Err(response) = grant.require_own_page(headers) {
                    return *response;
                }
                caller = Some(super::card_answer::Caller::Session(grant.caller()));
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
    if let Some(caller) = caller {
        request.extensions_mut().insert(caller);
    }
    let mut response = next.run(request).await;
    if let Some(grant) = renewal {
        grant.apply_renewal(&mut response);
    }
    response
}
