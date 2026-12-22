use crate::desktop::{Desktop, FixturePeer, Refusal};
use axum::{http::HeaderMap, response::Response};

#[derive(Clone, Copy)]
pub(super) enum Needs {
    Client,
    Admin,
}

/// The paired phone behind a request, or none when it carries no session. A browser's cookie session is refused:
/// only the session store can tell it comes from its own page.
pub(super) fn phone(
    desktop: &Desktop,
    headers: &HeaderMap,
    needs: Needs,
) -> Result<Option<String>, Box<Response>> {
    let Some(sessions) = desktop.session_authority() else {
        return Ok(None);
    };
    let grant = match needs {
        Needs::Admin => sessions.write_admin_session(headers)?,
        Needs::Client => {
            let grant = sessions.read_session(headers)?;
            if let Some(grant) = &grant {
                grant.require_client()?;
            }
            grant
        }
    };
    let Some(grant) = grant else {
        return Ok(None);
    };
    grant
        .phone_id()
        .map(|id| Some(id.to_owned()))
        .ok_or_else(|| Box::new(crate::protocol::refusal_response(Refusal::UnknownSession)))
}

/// Choosing a version and retrying are in the client scope's list, so a paired phone takes them as a Companion does,
/// which pinned Node does too (`requirePinnedClientThread`). Nothing else uses this.
pub(super) fn mutation_peer(
    desktop: &Desktop,
    headers: &HeaderMap,
) -> Result<FixturePeer, Box<Response>> {
    match phone(desktop, headers, Needs::Client) {
        Ok(Some(_)) => Ok(FixturePeer::Companion),
        Ok(None) => desktop
            .authorize_fixture_mutation(headers)
            .map_err(|refusal| Box::new(crate::protocol::refusal_response(refusal))),
        Err(response) => Err(response),
    }
}
