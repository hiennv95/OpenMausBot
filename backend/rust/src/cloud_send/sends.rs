//! `POST /api/cloud-send/chats`: whether a send adds nothing, which this server can answer exactly.

use super::chats::{Roster, array, truthy};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io;

pub const BODY_MAX: usize = 64 * 1024 * 1024;
const CONVERSATIONS_MAX: usize = 200;
const ROWS_MAX: usize = 1200;
const ROOM_NAME_MAX: usize = 100;
const ROOM_MEMBERS_MAX: usize = 200;
const ROOM_BULLETIN_MAX: usize = 12_000;

pub struct Conversation {
    pub bot: Option<String>,
    pub room: Option<String>,
    pub room_info: Option<Vec<String>>,
    pub thread: String,
    pub has_task: bool,
    pub task_thread: Option<String>,
    pub row_ids: Vec<String>,
    pub sent: bool,
}

pub enum Verdict {
    Nothing(Value),
    Adds,
}

fn length(text: &str) -> usize {
    text.chars().count()
}

fn word(value: &Value, most: usize) -> Option<String> {
    let text = value.as_str()?;
    ((1..=most).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')))
    .then(|| text.to_owned())
}

fn finite(value: &Value) -> bool {
    value.as_f64().is_some_and(f64::is_finite)
}

fn room_info(value: &Value) -> Option<Vec<String>> {
    let info = value.as_object()?;
    let name = info.get("name")?.as_str()?;
    let bulletin = info.get("bulletin")?.as_str()?;
    let members = info.get("memberIds")?.as_array()?;
    ((1..=ROOM_NAME_MAX).contains(&length(name))
        && length(bulletin) <= ROOM_BULLETIN_MAX
        && members.len() <= ROOM_MEMBERS_MAX)
        .then_some(())?;
    members
        .iter()
        .map(|id| {
            id.as_str()
                .filter(|id| length(id) <= 128)
                .map(str::to_owned)
        })
        .collect()
}

fn conversation(value: &Value) -> Option<Conversation> {
    let entry = value.as_object()?;
    let owner = |key: &str| match entry.get(key) {
        None => Some(None),
        Some(id) => word(id, 128).map(Some),
    };
    let (bot, room) = (owner("bot")?, owner("room")?);
    (bot.is_some() != room.is_some()).then_some(())?;
    let task = match entry.get("task")? {
        Value::Null => None,
        Value::Object(task) => {
            let thread = task.get("threadId")?.as_str()?.to_owned();
            finite(task.get("createdAt")?).then_some(())?;
            Some(thread)
        }
        _ => return None,
    };
    let rows = entry
        .get("rows")?
        .as_array()
        .filter(|rows| rows.len() <= ROWS_MAX)?;
    let row_ids = rows
        .iter()
        .map(|row| {
            let row = row.as_object()?;
            finite(row.get("at")?).then_some(())?;
            row.get("id")?
                .as_str()
                .filter(|id| (1..=200).contains(&length(id)))
                .map(str::to_owned)
        })
        .collect::<Option<Vec<_>>>()?;
    match entry.get("leaf")? {
        Value::Null => {}
        Value::String(leaf) if length(leaf) <= 200 => {}
        _ => return None,
    }
    Some(Conversation {
        bot,
        room,
        room_info: match entry.get("roomInfo") {
            None => None,
            Some(info) => Some(room_info(info)?),
        },
        thread: word(entry.get("threadId")?, 200)?,
        has_task: task.is_some(),
        task_thread: task,
        row_ids,
        sent: entry.get("sent")?.as_bool()?,
    })
}

/// `{ v: 1, dataDir, conversations }` as Node's `sentSchema` takes it; None when it refuses.
pub fn sent(body: &Value) -> Option<Vec<Conversation>> {
    let object = body.as_object()?;
    (object.get("v")?.as_f64() == Some(1.0)).then_some(())?;
    (1..=4096)
        .contains(&length(object.get("dataDir")?.as_str()?))
        .then_some(())?;
    object
        .get("conversations")?
        .as_array()
        .filter(|list| list.len() <= CONVERSATIONS_MAX)?
        .iter()
        .map(conversation)
        .collect()
}

fn task_threads(record: &Value) -> Vec<&str> {
    array(record, "tasks")
        .iter()
        .filter_map(|task| task["threadId"].as_str())
        .collect()
}

/// Node's `conversations(side)`: each owner's task threads, then its own, unless it listed that already.
fn bot_yields(id: &str, tasks: &[&str], main: &str) -> Vec<(String, String, bool)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for thread in tasks {
        if seen.insert(*thread) {
            out.push((format!("bot:{id}"), (*thread).to_owned(), true));
        }
    }
    if !seen.contains(main) {
        out.push((format!("bot:{id}"), main.to_owned(), false));
    }
    out
}

fn room_yields(id: &str, dm: bool, tasks: &[&str], main: &str) -> Vec<(String, String, bool)> {
    let owner = format!("group:{id}");
    if dm || tasks.is_empty() {
        return vec![(owner, main.to_owned(), false)];
    }
    tasks
        .iter()
        .map(|thread| (owner.clone(), (*thread).to_owned(), true))
        .collect()
}

fn held_ids(db: &Connection, thread: &str) -> io::Result<HashSet<String>> {
    let mut statement = db
        .prepare("SELECT id FROM messages WHERE thread_id = ?1")
        .map_err(io::Error::other)?;
    let ids = statement
        .query_map([thread], |row| row.get::<_, String>(0))
        .map_err(io::Error::other)?;
    ids.collect::<Result<_, _>>().map_err(io::Error::other)
}

/// What Node's `addSentChats` does when nothing is added: which conversations it takes, leaves waiting or finds
/// removed. `Adds` when any conversation would add a row, a conversation or a room.
pub fn decide(db: &Connection, roster: &Roster, sent: &[Conversation]) -> io::Result<Verdict> {
    let mut busy: HashSet<&str> = HashSet::new();
    for bot in roster.bots {
        if truthy(bot.get("busy")) {
            busy.extend(bot["threadId"].as_str());
        }
        for task in array(bot, "tasks") {
            if truthy(task.get("busy")) {
                busy.extend(task["threadId"].as_str());
            }
        }
    }
    for room in roster.rooms {
        if truthy(room.get("busyBotId")) {
            busy.extend(room["threadId"].as_str());
            busy.extend(task_threads(room));
        }
    }
    let mut homes: HashMap<String, String> = HashMap::new();
    for bot in roster.bots {
        let Some(id) = bot["id"].as_str() else {
            continue;
        };
        for (owner, thread, _) in bot_yields(
            id,
            &task_threads(bot),
            bot["threadId"].as_str().unwrap_or(""),
        ) {
            homes.insert(thread, owner);
        }
    }
    for room in roster.rooms {
        let Some(id) = room["id"].as_str() else {
            continue;
        };
        for (owner, thread, _) in room_yields(
            id,
            room["dm"] == true,
            &task_threads(room),
            room["threadId"].as_str().unwrap_or(""),
        ) {
            homes.insert(thread, owner);
        }
    }
    let known = |id: &str| roster.bots.iter().any(|bot| bot["id"] == id);
    let (mut accepted, mut waiting, mut removed) = (Vec::new(), Vec::new(), Vec::new());
    for entry in sent {
        let thread = entry.thread.as_str();
        if busy.contains(thread) {
            waiting.push(thread);
            continue;
        }
        let none_stored = |db: &Connection| held_ids(db, thread).map(|held| held.is_empty());
        let (owner, side) = if let Some(id) = &entry.bot {
            let Some(bot) = roster.bots.iter().find(|bot| bot["id"] == id.as_str()) else {
                waiting.push(thread);
                continue;
            };
            let listed = bot["threadId"] == thread || task_threads(bot).contains(&thread);
            if entry.sent && !listed && none_stored(db)? {
                removed.push(thread);
                continue;
            }
            let main = if entry.has_task {
                bot["threadId"].as_str().unwrap_or("")
            } else {
                thread
            };
            let tasks: Vec<&str> = entry.task_thread.as_deref().into_iter().collect();
            (format!("bot:{id}"), bot_yields(id, &tasks, main))
        } else {
            let id = entry.room.as_deref().unwrap_or_default();
            let found = roster.rooms.iter().find(|room| room["id"] == id);
            match found {
                Some(room) if room["dm"] == true => {
                    waiting.push(thread);
                    continue;
                }
                None if entry.sent => {
                    removed.push(thread);
                    continue;
                }
                None => {
                    let members = entry.room_info.iter().flatten().any(|member| known(member));
                    let live = homes.contains_key(thread);
                    if members && !live {
                        return Ok(Verdict::Adds);
                    }
                    waiting.push(thread);
                    continue;
                }
                Some(room) => {
                    let listed = room["threadId"] == thread || task_threads(room).contains(&thread);
                    if entry.sent && !listed && none_stored(db)? {
                        removed.push(thread);
                        continue;
                    }
                    let main = if entry.has_task {
                        room["threadId"].as_str().unwrap_or("")
                    } else {
                        thread
                    };
                    let tasks: Vec<&str> = entry.task_thread.as_deref().into_iter().collect();
                    (format!("group:{id}"), room_yields(id, false, &tasks, main))
                }
            }
        };
        for (_, at, is_task) in side {
            if at != thread || entry.row_ids.is_empty() {
                continue;
            }
            if homes.get(&at) == Some(&owner) {
                let held = held_ids(db, &at)?;
                if entry.row_ids.iter().any(|id| !held.contains(id)) {
                    return Ok(Verdict::Adds);
                }
            } else if !homes.contains_key(&at) && is_task && held_ids(db, &at)?.is_empty() {
                return Ok(Verdict::Adds);
            }
        }
        accepted.push(thread);
    }
    Ok(Verdict::Nothing(json!({
        "conversations": 0,
        "messages": 0,
        "accepted": accepted,
        "waiting": waiting,
        "removed": removed,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db(rows: &[(&str, &str)]) -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute("CREATE TABLE messages (thread_id TEXT, id TEXT)", [])
            .unwrap();
        for (thread, id) in rows {
            db.execute("INSERT INTO messages VALUES (?1, ?2)", [thread, id])
                .unwrap();
        }
        db
    }

    fn one(body: Value) -> Vec<Conversation> {
        sent(&json!({"v": 1, "dataDir": "/x", "conversations": [body]})).unwrap()
    }

    fn mine(thread: &str, ids: &[&str]) -> Value {
        let rows: Vec<Value> = ids.iter().map(|id| json!({"id": id, "at": 1})).collect();
        json!({"bot": "b1", "threadId": thread, "task": null, "rows": rows, "leaf": null, "sent": false})
    }

    fn roster() -> (Vec<Value>, Vec<Value>) {
        (
            vec![
                json!({"id": "b1", "threadId": "t1", "tasks": [{"threadId": "t2", "busy": true}]}),
            ],
            vec![json!({"id": "r1", "threadId": "rt", "dm": true})],
        )
    }

    fn decided(rows: &[(&str, &str)], body: Value) -> Verdict {
        let (bots, rooms) = roster();
        decide(
            &db(rows),
            &Roster {
                bots: &bots,
                rooms: &rooms,
            },
            &one(body),
        )
        .unwrap()
    }

    #[test]
    fn rows_held_are_taken_and_a_new_one_adds() {
        let held = [("t1", "a"), ("t1", "b")];
        let Verdict::Nothing(answer) = decided(&held, mine("t1", &["a", "b"])) else {
            panic!("adds");
        };
        assert_eq!(answer["accepted"], json!(["t1"]));
        assert!(matches!(
            decided(&held, mine("t1", &["a", "c"])),
            Verdict::Adds
        ));
    }

    #[test]
    fn a_busy_thread_and_a_direct_room_wait() {
        let Verdict::Nothing(answer) = decided(&[], mine("t2", &["a"])) else {
            panic!("adds");
        };
        assert_eq!(answer["waiting"], json!(["t2"]));
        let Verdict::Nothing(answer) = decided(
            &[],
            json!({"room": "r1", "threadId": "rt", "task": null, "rows": [{"id": "a", "at": 1}], "leaf": null, "sent": false}),
        ) else {
            panic!("adds");
        };
        assert_eq!(answer["waiting"], json!(["rt"]));
    }

    #[test]
    fn a_conversation_not_yet_here_adds_only_with_a_task() {
        let mut fresh = mine("t9", &["a"]);
        assert!(matches!(decided(&[], fresh.clone()), Verdict::Nothing(_)));
        fresh["task"] = json!({"threadId": "t9", "createdAt": 1});
        assert!(matches!(decided(&[], fresh.clone()), Verdict::Adds));
        fresh["sent"] = json!(true);
        let Verdict::Nothing(answer) = decided(&[], fresh) else {
            panic!("adds");
        };
        assert_eq!(answer["removed"], json!(["t9"]));
    }

    #[test]
    fn the_schema_takes_what_node_takes() {
        let bad = |change: Value| {
            let mut body = mine("t1", &["a"]);
            body.as_object_mut()
                .unwrap()
                .extend(change.as_object().unwrap().clone());
            sent(&json!({"v": 1, "dataDir": "/x", "conversations": [body]})).is_none()
        };
        assert!(bad(json!({"room": "r"})));
        assert!(bad(json!({"threadId": "a b"})));
        assert!(bad(json!({"leaf": 5})));
        assert!(bad(json!({"rows": [{"id": "", "at": 1}]})));
        assert!(bad(json!({"task": {"threadId": "t"}})));
        assert!(!bad(json!({"extra": 1})));
    }
}
