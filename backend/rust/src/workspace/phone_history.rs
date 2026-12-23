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

/// What pinned Node answers to a path no route matches: the caller's authority first, then 404.
pub(super) fn no_route(desktop: &Desktop, request: &axum::extract::Request) -> Response {
    use axum::response::IntoResponse;
    match phone(desktop, request.headers(), Needs::Admin) {
        Err(refusal) => return *refusal,
        Ok(Some(_)) => {}
        Ok(None) => {
            if let Err(refusal) = desktop.authorize_fixture_mutation(request.headers()) {
                return crate::protocol::refusal_response(refusal);
            }
        }
    }
    (
        axum::http::StatusCode::NOT_FOUND,
        axum::Json(serde_json::json!({
            "error": format!("no route: {} {}", request.method(), request.uri().path())
        })),
    )
        .into_response()
}

/// The body of a request, read without holding anything; a body over the limit is drained and answered 413.
pub(super) async fn read_limited(
    body: axum::body::Body,
    limit: usize,
) -> Result<Vec<u8>, Box<Response>> {
    use axum::response::IntoResponse;
    use futures_util::StreamExt;
    let refuse = |status: axum::http::StatusCode, message: &str| {
        Box::new((status, axum::Json(serde_json::json!({ "error": message }))).into_response())
    };
    let mut stream = body.into_data_stream();
    let mut kept = Vec::new();
    let mut size = 0usize;
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            return Err(refuse(
                axum::http::StatusCode::BAD_REQUEST,
                "request body could not be read",
            ));
        };
        size += chunk.len();
        if size <= limit {
            kept.extend_from_slice(&chunk);
        }
    }
    if size > limit {
        return Err(refuse(
            axum::http::StatusCode::PAYLOAD_TOO_LARGE,
            "body too large",
        ));
    }
    Ok(kept)
}
