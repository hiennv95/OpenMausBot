use super::move_body::{self, Ask, Refused};
use super::move_hold::{Held, Moves, Stop};
use super::{LeaseMutex, Reads, error};
use crate::desktop::Desktop;
use crate::workspace::own_home::NOT_ONE_OWNER;
use crate::workspace::{CompanionRead, Workspace, now_ms};
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Weak};
use std::time::Duration;

const NOT_OWNER: &str = "Only this place's owner moves a bot to or from it.";
const SWEEP_EVERY: Duration = Duration::from_secs(15);

pub(super) fn require_desktop_main(
    reads: &Reads,
    headers: &HeaderMap,
    companion: bool,
) -> Result<(), Box<Response>> {
    let browser = headers.contains_key("sec-fetch-site")
        || headers.contains_key("sec-fetch-dest")
        || (headers.contains_key(header::ORIGIN)
            && headers
                .get(header::UPGRADE)
                .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"websocket")));
    if companion || browser || reads.app.desktop.authorize_write(headers).is_err() {
        return Err(Box::new(error(StatusCode::FORBIDDEN, NOT_OWNER)));
    }
    Ok(())
}

/// The key a place goes by in the bot link: the first 8 hex of the hash of its identity.
fn self_team(environment_id: &str) -> String {
    let digest = Sha256::digest(environment_id.as_bytes());
    format!(
        "place-s{}",
        digest[..4]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    )
}

fn moves<'a>(
    desktop: &Desktop,
    workspace: &'a Workspace,
    lease: &'a WorkspaceLease,
    now: u64,
) -> Moves<'a> {
    Moves {
        lease,
        workspace,
        self_team: self_team(desktop.environment_id()),
        now,
    }
}

/// The session of a paired phone or a browser holding the admin scope that asks, if one does.
pub(super) fn phone_session(
    reads: &Reads,
    headers: &HeaderMap,
    method: &Method,
    companion: bool,
) -> Result<Option<crate::standalone_sessions::SessionRead>, Box<Response>> {
    let reading = matches!(*method, Method::GET | Method::HEAD);
    if !companion && let Some(sessions) = reads.app.desktop.session_authority() {
        return if reading {
            sessions.read_workspace_session(headers, true)
        } else {
            sessions.write_admin_session(headers)
        };
    }
    Ok(None)
}

/// Whether a paired phone asks (a session holding the admin scope) rather than the desktop's main process.
pub(super) fn authorize(
    reads: &Reads,
    headers: &HeaderMap,
    method: &Method,
    companion: bool,
) -> Result<bool, Box<Response>> {
    let reading = matches!(*method, Method::GET | Method::HEAD);
    if phone_session(reads, headers, method, companion)?.is_some() {
        return Ok(true);
    }
    let gate = if reading {
        reads.app.desktop.authorize_read(headers).map(drop)
    } else {
        reads.app.desktop.authorize_write(headers)
    };
    gate.map_err(|refusal| Box::new(crate::protocol::refusal_response(refusal)))?;
    if companion {
        require_desktop_main(reads, headers, true)?;
    }
    Ok(false)
}

/// A paired phone is this place's owner only where nobody else signs in (Node's own-home.ts `ownServerOwner`).
pub(super) async fn require_one_owner(
    reads: &Reads,
    email: Option<String>,
) -> Result<(), Box<Response>> {
    let (app, lease) = (reads.app.clone(), reads.lease.clone().lock_owned().await);
    let one_owner = tokio::task::spawn_blocking(move || {
        lease.ensure_current()?;
        moves(&app.desktop, &app.workspace, &lease, now_ms()?).owns(email.as_deref())
    })
    .await;
    match one_owner {
        Ok(Ok(true)) => Ok(()),
        Ok(Ok(false)) => Err(Box::new(error(StatusCode::FORBIDDEN, NOT_OWNER))),
        _ => Err(Box::new(error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Could not estimate this bot's move.",
        ))),
    }
}

pub(super) async fn serve(
    State(reads): State<Reads>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    body: Body,
) -> Response {
    let phone = match authorize(&reads, &headers, &method, companion.is_some()) {
        Ok(phone) => phone,
        Err(refusal) => return *refusal,
    };
    let Some(id) = uri
        .path()
        .strip_prefix("/api/bot-moves/")
        .filter(|id| super::move_size::segment_id(id, 128))
    else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": format!("no route: {method} {}", uri.path())})),
        )
            .into_response();
    };
    let id = id.to_owned();
    match method {
        Method::GET => return read(reads, id).await,
        Method::DELETE => {
            return write(reads, move |moves| {
                Ok(match moves.release(&id)? {
                    Ok(()) => (StatusCode::OK, json!({"v": 1, "released": true})),
                    Err(error) => (StatusCode::CONFLICT, json!({"error": error})),
                })
            })
            .await;
        }
        Method::POST => {}
        _ => return error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed"),
    }
    let ask = match move_body::read(body).await {
        Ok(ask) => ask,
        Err(Refused::TooLarge) => return error(StatusCode::PAYLOAD_TOO_LARGE, "body too large"),
        Err(Refused::NotJson) => return error(StatusCode::BAD_REQUEST, "invalid JSON body"),
        Err(Refused::Shape) => return error(StatusCode::BAD_REQUEST, move_body::SEND),
    };
    if ask.place()
        && !phone
        && let Err(refusal) = require_desktop_main(&reads, &headers, false)
    {
        return *refusal;
    }
    write(reads, move |moves| {
        if phone && ask.place() && !moves.one_owner()? {
            return Ok((StatusCode::FORBIDDEN, json!({"error": NOT_OWNER})));
        }
        act(moves, &id, ask)
    })
    .await
}

fn act(moves: &Moves<'_>, id: &str, ask: Ask) -> Result<(StatusCode, Value), Stop> {
    if ask.begins() && !moves.takes_move()? {
        return Ok((
            StatusCode::CONFLICT,
            json!({"error": NOT_ONE_OWNER, "shared": true}),
        ));
    }
    let refused = |error: String| {
        let mut body = json!({"error": error});
        if !moves.is_holding(id) {
            body["held"] = json!(false);
        }
        (StatusCode::CONFLICT, body)
    };
    Ok(match ask {
        Ask::Back(team) => match moves.back(id, &team)? {
            Ok(()) => (StatusCode::OK, json!({"v": 1, "released": true})),
            Err(error) => (StatusCode::CONFLICT, json!({"error": error})),
        },
        Ask::Repoint { team, from } => match moves.repoint(id, &from, &team)? {
            Ok(moved) => (StatusCode::OK, json!({"v": 1, "movedTo": moved})),
            Err(error) => (StatusCode::CONFLICT, json!({"error": error})),
        },
        Ask::Arrived { team, on, .. } => match moves.arrived(id, &team, &on)? {
            Ok(facts) => (StatusCode::OK, json!({"v": 1, "arrived": facts})),
            Err(error) => refused(error),
        },
        Ask::Moved { team, .. } => match moves.moved(id, &team)? {
            Ok(moved) => (StatusCode::OK, json!({"v": 1, "movedTo": moved})),
            Err(error) => refused(error),
        },
        Ask::Moving { team, .. } => held(moves.hold(id, &team, false)?),
        Ask::Returning { team, .. } => held(moves.hold(id, &team, true)?),
    })
}

fn held(answer: Held) -> (StatusCode, Value) {
    match answer {
        Held::Moved(moved) => (StatusCode::OK, json!({"v": 1, "movedTo": moved})),
        Held::Busy(name) => (
            StatusCode::CONFLICT,
            json!({"error": format!("{name} is answering. The move goes on once it is done."), "busy": name}),
        ),
        Held::Refused { error, here } => {
            let mut body = json!({"error": error});
            if here {
                body["here"] = json!(true);
            }
            (StatusCode::CONFLICT, body)
        }
    }
}

async fn read(reads: Reads, id: String) -> Response {
    let Some(permit) = reads.slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let lease = reads.lease.clone().lock_owned().await;
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        lease.ensure_current()?;
        moves(&reads.app.desktop, &reads.app.workspace, &lease, now_ms()?).state(&id)
    })
    .await;
    match result {
        Ok(Ok(Some(state))) => {
            let mut body = json!({"v": 1});
            body.as_object_mut()
                .expect("object")
                .extend(state.as_object().expect("state").clone());
            Json(body).into_response()
        }
        Ok(Ok(None)) => error(StatusCode::NOT_FOUND, "This bot is no longer here."),
        Ok(Err(cause)) => {
            eprintln!("bot move: {cause}");
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Could not read this bot's move.",
            )
        }
        _ => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Could not read this bot's move.",
        ),
    }
}

async fn write(
    reads: Reads,
    work: impl FnOnce(&Moves<'_>) -> Result<(StatusCode, Value), Stop> + Send + 'static,
) -> Response {
    let lease = reads.lease.clone().lock_owned().await;
    let result = tokio::task::spawn_blocking(move || {
        lease.ensure_current()?;
        work(&moves(
            &reads.app.desktop,
            &reads.app.workspace,
            &lease,
            now_ms()?,
        ))
    })
    .await;
    match result {
        Ok(Ok((status, body))) => (status, Json(body)).into_response(),
        Ok(Err(Stop::Cannot(message))) => error(StatusCode::SERVICE_UNAVAILABLE, message),
        Ok(Err(Stop::Passed(message))) => (
            StatusCode::BAD_REQUEST,
            axum::Json(serde_json::json!({"error": message})),
        )
            .into_response(),
        Ok(Err(Stop::Io(cause))) => {
            eprintln!("bot move: {cause}");
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Could not save this bot's move.",
            )
        }
        _ => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Could not save this bot's move.",
        ),
    }
}

/// Lapsing holds not renewed in time let their bots go on, as a stopped move does. Ends once the server lets the
/// workspace go, which it must not hold up.
pub(super) fn sweep_lapsed(
    desktop: Arc<Desktop>,
    workspace: Arc<Workspace>,
    lease: Weak<LeaseMutex<WorkspaceLease>>,
) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    runtime.spawn(async move {
        let mut tick =
            tokio::time::interval_at(tokio::time::Instant::now() + SWEEP_EVERY, SWEEP_EVERY);
        loop {
            tick.tick().await;
            let Some(lease) = lease.upgrade() else {
                return;
            };
            let Ok(lease) = lease.try_lock_owned() else {
                continue;
            };
            let (desktop, workspace) = (desktop.clone(), workspace.clone());
            let _ = tokio::task::spawn_blocking(move || {
                lease.ensure_current()?;
                moves(&desktop, &workspace, &lease, now_ms()?)
                    .sweep()
                    .map_err(|_| std::io::Error::other("sweep"))
            })
            .await;
        }
    });
}
