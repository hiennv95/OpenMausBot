//! The internal reading tools that answer from the roster alone.

use super::roster::{self, Roster, RosterSource, Unsupported};
use serde_json::{Value, json};

const NOTE: &str = "Each bot uses its own environment and permissions. To give a teammate a file, pass it with coordinate_bots files; a bare path only works when the recipient can already read it.";

/// `GET /api/internal/room-targets` on a workspace with no rooms: the bots the caller may reach. A workspace with a room
/// needs `roomHandoffProblem`, which is not ported.
pub fn room_targets(
    source: &dyn RosterSource,
    roster: &Roster,
    bot_id: &str,
    thread_id: &str,
) -> Result<(u16, Value), Unsupported> {
    let Some(has_task) = source.without_rooms(bot_id, thread_id) else {
        return Err(Unsupported("the rooms' hand-off rule (roomHandoffProblem)"));
    };
    let from = roster.bots.iter().find(|bot| bot["id"] == bot_id);
    if from.is_none_or(|bot| bot["hidden"] == true) {
        return Ok((
            403,
            json!({ "error": "The addressed agent no longer exists" }),
        ));
    }
    if !has_task {
        return Ok((
            403,
            json!({ "error": "Destination bot task no longer exists" }),
        ));
    }
    let listed = roster::peers(roster, bot_id)?;
    let bots: Vec<Value> = listed["bots"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|peer| {
            let raw = roster.bots.iter().find(|bot| bot["id"] == peer["id"])?;
            let mut out = serde_json::Map::new();
            for key in ["id", "name", "title", "section"] {
                if let Some(value) = raw.get(key) {
                    out.insert(key.into(), value.clone());
                }
            }
            out.insert(
                "busy".into(),
                raw.get("busy").cloned().unwrap_or(Value::Null),
            );
            Some(Value::Object(out))
        })
        .collect();
    Ok((
        200,
        json!({ "currentRoom": null, "bots": bots, "rooms": [], "note": NOTE }),
    ))
}

/// What a route Rust does not serve needs, said in its 501, so a caller knows which call is missing.
pub fn missing(method: &axum::http::Method, path: &str) -> Option<&'static str> {
    let write = method == axum::http::Method::POST;
    Some(match path.strip_prefix("/api/internal/")? {
        "threads" if !write => {
            "the coordinator's thread activity, queue position and settled hand-offs"
        }
        "threads" => "starting a bot's turn (startTurn) for the new thread",
        "models" => "the live engine registry: each instance's models, availability and sign-in",
        "engine-limits" => "the engines' account limit probes",
        "shared-computers" => "the computer-lending service",
        "post-to-thread" | "post-to-room" | "retry-thread" => {
            "starting or queuing a bot's turn in an existing thread"
        }
        "create-bot" | "create-room" | "manage-room" => {
            "a bot or room write through the registry with the person's approval rules"
        }
        "thread-title" | "main-thread" | "thread-close" => "a conversation edit made from a turn",
        "team-memory"
        | "trigger-requests"
        | "model-requests"
        | "profile-requests"
        | "team-setup-requests"
        | "bot-deletion-requests"
        | "connectors/request" => "an approval card the person answers in the app",
        "options-card" => "an options card the person answers in the app",
        "voice-note" | "fill-login" | "vm-exec" | "computer/select" => {
            "a lent or controlled device"
        }
        _ => return None,
    })
}
