use super::{CompanionRead, ReadGrant};
use crate::desktop::{Desktop, FixturePeer};
use axum::extract::Extension;
use axum::http::{HeaderMap, Method};
use axum::response::Response;

/// A caller holding pinned Node's admin scope: the desktop owner, a paired phone (the owner's device), or a session
/// with that scope.
pub(super) enum Caller {
    Owner,
    Phone,
    Session(Box<crate::standalone_sessions::SessionRead>),
    Reader(ReadGrant),
}

impl Caller {
    pub(super) fn phone(&self) -> bool {
        matches!(self, Self::Phone)
    }

    pub(super) fn respond(&self, response: Response) -> Response {
        match self {
            Self::Session(session) => {
                let mut response = response;
                session.apply_renewal(&mut response);
                response
            }
            Self::Reader(grant) => grant.response(response),
            Self::Owner | Self::Phone => response,
        }
    }
}

fn peer(peer: Result<FixturePeer, crate::desktop::Refusal>) -> Result<Caller, Box<Response>> {
    match peer {
        Ok(FixturePeer::Local) => Ok(Caller::Owner),
        Ok(FixturePeer::Companion) => Ok(Caller::Phone),
        Err(refusal) => Err(Box::new(crate::protocol::refusal_response(refusal))),
    }
}

/// Either, by what the request does.
pub(super) fn admitted(
    desktop: &Desktop,
    headers: &HeaderMap,
    companion: &Option<Extension<CompanionRead>>,
    method: &Method,
) -> Result<Caller, Box<Response>> {
    if matches!(*method, Method::GET | Method::HEAD) {
        reader(desktop, headers, companion)
    } else {
        writer(desktop, headers, companion)
    }
}

/// Asking to change something.
pub(super) fn writer(
    desktop: &Desktop,
    headers: &HeaderMap,
    companion: &Option<Extension<CompanionRead>>,
) -> Result<Caller, Box<Response>> {
    if companion.is_some() {
        return Ok(Caller::Phone);
    }
    if let Some(sessions) = desktop.session_authority()
        && let Some(session) = sessions.write_admin_session(headers)?
    {
        return Ok(Caller::Session(Box::new(session)));
    }
    peer(desktop.authorize_fixture_mutation(headers))
}

/// Reading what only an admin reads.
pub(super) fn reader(
    desktop: &Desktop,
    headers: &HeaderMap,
    companion: &Option<Extension<CompanionRead>>,
) -> Result<Caller, Box<Response>> {
    if companion.is_some() {
        return Ok(Caller::Phone);
    }
    if let Some(sessions) = desktop.session_authority()
        && let Some(session) = sessions.read_workspace_session(headers, true)?
    {
        return Ok(Caller::Session(Box::new(session)));
    }
    peer(desktop.authorize_fixture_read(headers))
}
