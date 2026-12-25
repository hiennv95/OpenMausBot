//! The internal reading tools that answer from the roster and the rooms.

use super::reach::handoff_problem;
use super::roster::{self, Roster, RosterSource, Unsupported};
use serde_json::{Value, json};

const NOTE: &str = "Each bot uses its own environment and permissions. To give a teammate a file, pass it with coordinate_bots files; a bare path only works when the recipient can already read it.";

fn holds(room: &Value, thread_id: &str) -> bool {
    room["threadId"] == thread_id
        || room["tasks"]
            .as_array()
            .is_some_and(|tasks| tasks.iter().any(|task| task["threadId"] == thread_id))
}

fn seats(room: &Value, bot_id: &str) -> bool {
    room["memberIds"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id == bot_id))
}

fn folder(room: &Value) -> Value {
    room["cwd"]
        .as_str()
        .filter(|cwd| !cwd.is_empty())
        .map_or(Value::Null, |cwd| json!(cwd))
}

/// The members of `room` that `bot_id` may hand work to there (`roomHandoffProblem`): in a room people put both in, the
/// department rule does not hold.
fn addressable(roster: &Roster, room: &Value, bot_id: &str) -> Vec<Value> {
    let together = seats(room, bot_id);
    room["memberIds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|id| *id != bot_id)
        .filter_map(|id| roster.bots.iter().find(|bot| bot["id"] == *id))
        .filter(|bot| bot["hidden"] != true)
        .filter(|bot| {
            together
                || handoff_problem(roster, bot_id, bot["id"].as_str().unwrap_or(""), false)
                    .is_none()
        })
        .map(|bot| shown(bot, &["id", "name", "title"]))
        .collect()
}

fn shown(bot: &Value, keys: &[&str]) -> Value {
    let mut out = serde_json::Map::new();
    for key in keys {
        if let Some(value) = bot.get(*key) {
            out.insert((*key).into(), value.clone());
        }
    }
    out.insert(
        "busy".into(),
        bot.get("busy").cloned().unwrap_or(Value::Null),
    );
    Value::Object(out)
}

/// `GET /api/internal/room-targets`: the bots the caller may reach, and the rooms it may hand work into.
pub fn room_targets(
    source: &dyn RosterSource,
    roster: &Roster,
    bot_id: &str,
    thread_id: &str,
) -> Result<(u16, Value), Unsupported> {
    let Some(talks) = source.talks(bot_id, thread_id) else {
        return Err(Unsupported("the rooms"));
    };
    let refused = |words: &str| Ok((403, json!({ "error": words })));
    let current = talks
        .rooms
        .iter()
        .find(|room| holds(&room.record, thread_id));
    if current.is_some_and(|room| room.record["dm"] == true || !seats(&room.record, bot_id)) {
        return refused("Coordination needs a room you are a member of, or your own conversation.");
    }
    let from = roster.bots.iter().find(|bot| bot["id"] == bot_id);
    if from.is_none_or(|bot| bot["hidden"] == true) {
        return refused("The addressed agent no longer exists");
    }
    if current.is_none() && !talks.own {
        return refused("Destination bot task no longer exists");
    }
    if current.is_some_and(|room| room.pending) {
        return refused("Destination room setup is unfinished");
    }
    let listed = roster::peers(roster, bot_id)?;
    let bots: Vec<Value> = listed["bots"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|peer| {
            let raw = roster.bots.iter().find(|bot| bot["id"] == peer["id"])?;
            Some(shown(raw, &["id", "name", "title", "section"]))
        })
        .collect();
    let rooms: Vec<Value> = talks
        .rooms
        .iter()
        .filter(|room| room.record["dm"] != true && !room.pending)
        .filter_map(|room| {
            let members = addressable(roster, &room.record, bot_id);
            (!members.is_empty()).then(|| {
                json!({
                    "id": room.record["id"], "name": room.record["name"],
                    "workingFolder": folder(&room.record), "members": members,
                })
            })
        })
        .collect();
    let current = current.map(|room| {
        json!({
            "id": room.record["id"], "name": room.record["name"],
            "workingFolder": folder(&room.record),
        })
    });
    Ok((
        200,
        json!({ "currentRoom": current, "bots": bots, "rooms": rooms, "note": NOTE }),
    ))
}

/// What a route Rust does not serve needs, said in its 501, so a caller knows which call is missing.
pub fn missing(method: &axum::http::Method, path: &str) -> Option<&'static str> {
    if method != axum::http::Method::POST && path == "/api/internal/threads" {
        return None;
    }
    Some(match path.strip_prefix("/api/internal/")? {
        "threads" => "starting a bot's turn (startTurn) for the new thread",
        "models" => "the live engine registry: each instance's models, availability and sign-in",
        "engine-limits" => "the engines' account limit probes",
        "shared-computers" => "the computer-lending service",
        "post-to-thread" | "retry-thread" => {
            "starting or queuing a bot's turn in an existing thread"
        }
        "create-bot" => "a bot write through the registry with the person's approval rules",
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness_mcp::{TalkRoom, Talks};

    struct Rooms(Vec<(Value, bool)>);

    impl RosterSource for Rooms {
        fn roster(&self) -> Option<Roster> {
            Some(Roster {
                bots: vec![
                    json!({"id": "a", "name": "Ann", "section": "Ops"}),
                    json!({"id": "b", "name": "Bo", "section": "Sales", "title": "Seller"}),
                    json!({"id": "c", "name": "Cy", "section": "Ops", "busy": true}),
                    json!({"id": "old", "name": "Old", "section": "Ops", "hidden": true}),
                ],
                coordination: json!({"reach": "closed"}),
                elsewhere: false,
                on_computer: false,
            })
        }

        fn bot_api_thread(&self, _bot_id: &str, _thread_id: &str) -> bool {
            false
        }

        fn talks(&self, bot_id: &str, thread_id: &str) -> Option<Talks> {
            Some(Talks {
                own: bot_id == "a" && thread_id == "own",
                rooms: self
                    .0
                    .iter()
                    .map(|(record, pending)| TalkRoom {
                        record: record.clone(),
                        pending: *pending,
                    })
                    .collect(),
            })
        }
    }

    fn ask(rooms: Vec<(Value, bool)>, thread: &str) -> (u16, Value) {
        let source = Rooms(rooms);
        let roster = source.roster().unwrap();
        room_targets(&source, &roster, "a", thread).unwrap()
    }

    #[test]
    fn only_finished_rooms_with_a_member_to_reach_are_named() {
        let room = |id: &str, members: &[&str]| json!({"id": id, "name": id, "threadId": format!("t-{id}"), "memberIds": members});
        let mut dm = room("dm", &["a", "c"]);
        dm["dm"] = json!(true);
        let (status, answer) = ask(
            vec![
                (room("mine", &["a", "b", "old"]), false),
                (room("alone", &["a", "old"]), false),
                (room("new", &["a", "c"]), true),
                (dm, false),
            ],
            "own",
        );
        assert_eq!(status, 200);
        assert_eq!(answer["currentRoom"], Value::Null);
        assert_eq!(
            answer["rooms"],
            json!([{
                "id": "mine", "name": "mine", "workingFolder": null,
                "members": [{"id": "b", "name": "Bo", "title": "Seller", "busy": null}],
            }])
        );
    }

    #[test]
    fn a_conversation_that_is_not_the_bots_gets_no_targets() {
        let room = json!({"id": "r", "name": "R", "threadId": "t", "memberIds": ["b"]});
        assert_eq!(ask(vec![(room.clone(), false)], "t").0, 403);
        assert_eq!(ask(vec![(room, false)], "gone").0, 403);
    }
}
