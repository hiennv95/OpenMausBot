use super::{Reads, error};
use crate::workspace::{CompanionRead, folder, now_ms};
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::File;
use std::io;

const MAX_ROSTER_BYTES: usize = 8 * 1024 * 1024;
const MAX_ARRIVALS_BYTES: usize = 8 * 1024 * 1024;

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
        return Err(Box::new(error(
            StatusCode::FORBIDDEN,
            "Only this place's owner moves a bot to or from it.",
        )));
    }
    Ok(())
}

pub(super) async fn get(
    State(reads): State<Reads>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
) -> Response {
    let Some(id) = uri
        .path()
        .strip_prefix("/api/bot-moves/")
        .filter(|id| super::move_size::segment_id(id, 128))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Err(refusal) = require_desktop_main(&reads, &headers, companion.is_some()) {
        return *refusal;
    }
    if method != Method::GET {
        return error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    let Some(permit) = reads.slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Ok(lease) = reads.lease.try_lock_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let id = id.to_owned();
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        lease.ensure_current()?;
        read_state(&lease.open_root()?, &id, now_ms()?)
    })
    .await;
    match result {
        Ok(Ok(Some(state))) => Json(state).into_response(),
        Ok(Ok(None)) => error(StatusCode::NOT_FOUND, "This bot is no longer here."),
        _ => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Could not read this bot's move.",
        ),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredBot {
    id: String,
    moved_to: Option<Value>,
}

#[derive(Deserialize, Serialize)]
struct Place {
    id: String,
    name: String,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum HoldState {
    Moving,
    Moved,
}

#[derive(Deserialize, Serialize)]
struct PriorSettings {
    mcp: Option<Vec<String>>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Hold {
    team: Place,
    state: HoldState,
    at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    held: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lapse_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    back: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    arrival: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    had: Option<PriorSettings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    archived: Option<bool>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum DestinationKind {
    Computer,
    Cloud,
    Server,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct EnabledAutomations {
    routines: Vec<Place>,
    webhooks: Vec<Place>,
    app_events: Vec<Place>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct DisabledAutomations {
    webhooks: Vec<Place>,
    app_events: Vec<Place>,
    mcp_servers: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Arrival {
    v: u8,
    from: Place,
    hold: u64,
    at: u64,
    place: DestinationKind,
    on: EnabledAutomations,
    off_here: DisabledAutomations,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MoveState {
    v: u8,
    moved_to: Option<Hold>,
    holding: bool,
    arrived: Option<Arrival>,
}

fn read_state(root: &File, id: &str, now: u64) -> io::Result<Option<MoveState>> {
    let bots: Vec<StoredBot> = parse(&folder::read(root, "bots.json", MAX_ROSTER_BYTES)?)?;
    let Some(bot) = bots.into_iter().find(|bot| bot.id == id) else {
        return Ok(None);
    };
    let moved_to: Option<Hold> = bot.moved_to.map(serde_json::from_value).transpose()?;
    let holding = moved_to.as_ref().is_some_and(|hold| {
        hold.state != HoldState::Moving || hold.lapse_at.is_none_or(|at| at > now)
    });
    Ok(Some(MoveState {
        v: 1,
        moved_to,
        holding,
        arrived: read_arrival(root, id)?,
    }))
}

fn read_arrival(root: &File, id: &str) -> io::Result<Option<Arrival>> {
    let bytes = match folder::read(root, "bot-arrivals.json", MAX_ARRIVALS_BYTES) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut entries: serde_json::Map<String, Value> = parse(&bytes)?;
    let arrival: Option<Arrival> = entries
        .remove(id)
        .filter(|arrival| !arrival.is_null())
        .map(serde_json::from_value)
        .transpose()?;
    if arrival.as_ref().is_some_and(|facts| facts.v != 1) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(arrival)
}

fn parse<'de, T: Deserialize<'de>>(bytes: &'de [u8]) -> serde_json::Result<T> {
    serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
}
