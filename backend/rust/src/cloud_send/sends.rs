//! `POST /api/cloud-send/chats`: what a send does here, as Node's `addSentChats` does it.

use super::chats::{Person, Roster, array, stamped, truthy};
use super::made::{self, Made, RoomInfo};
use super::merge::merge_thread;
use super::restore::Paths;
use super::rows;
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
    pub room_info: Option<RoomInfo>,
    pub thread: String,
    pub has_task: bool,
    pub task_thread: Option<String>,
    pub row_ids: Vec<String>,
    pub rows: Vec<Value>,
    pub leaf: Option<String>,
    pub task: Option<Value>,
    pub sent: bool,
}

pub struct Sent {
    pub data_dir: String,
    pub conversations: Vec<Conversation>,
}

/// Rows to add to a conversation both sides have.
pub struct Merge {
    /// The bot, or when `room` the room, that has the conversation.
    pub bot: String,
    pub room: bool,
    pub thread: String,
    pub added: Vec<Value>,
    pub relinked: Vec<(String, Option<String>)>,
    pub leaf: Option<String>,
    pub newest: u64,
    pub order: Option<u64>,
    /// The entry a new conversation takes in its bot's list; None for a conversation the bot has.
    pub task: Option<Value>,
    /// The sender had outside guests in this conversation.
    pub outside: bool,
    /// The room this conversation's send makes, whose first task it is.
    pub made: Option<Made>,
}

pub enum Verdict {
    Nothing(Value),
    Writes(Vec<Merge>, Value),
    /// What this server cannot add yet, in words.
    Unserved(&'static str),
}

/// Who asks and where the rows came from.
pub struct Context<'a> {
    /// The asker is the owner's own session on a computer that is not this one: the owner's lines arrive as theirs.
    pub owner: Option<&'a Person>,
    pub destination: &'a str,
    /// The departments this server has registered; None when it cannot read them.
    pub sections: Option<&'a [String]>,
    /// Date.now(), which a room made here is stamped with.
    pub now: u64,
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

fn room_info(value: &Value) -> Option<RoomInfo> {
    let info = value.as_object()?;
    let name = info.get("name")?.as_str()?;
    let bulletin = info.get("bulletin")?.as_str()?;
    let members = info.get("memberIds")?.as_array()?;
    ((1..=ROOM_NAME_MAX).contains(&length(name))
        && length(bulletin) <= ROOM_BULLETIN_MAX
        && members.len() <= ROOM_MEMBERS_MAX)
        .then_some(())?;
    Some(RoomInfo {
        name: name.to_owned(),
        bulletin: bulletin.to_owned(),
        members: members
            .iter()
            .map(|id| {
                id.as_str()
                    .filter(|id| length(id) <= 128)
                    .map(str::to_owned)
            })
            .collect::<Option<_>>()?,
        responder: info.get("defaultResponder").cloned(),
        section: info.get("section").cloned(),
        set_up: info.get("setupCompletedAt").is_some_and(|at| !at.is_null()),
        floor: info
            .get("audienceFloor")
            .filter(|floor| truthy(Some(floor)))
            .cloned(),
    })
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
    let leaf = match entry.get("leaf")? {
        Value::Null => None,
        Value::String(leaf) if length(leaf) <= 200 => Some(leaf.clone()),
        _ => return None,
    };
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
        rows: rows.clone(),
        leaf,
        task: entry.get("task").filter(|task| task.is_object()).cloned(),
        sent: entry.get("sent")?.as_bool()?,
    })
}

/// `{ v: 1, dataDir, conversations }` as Node's `sentSchema` takes it; None when it refuses.
pub fn sent(body: &Value) -> Option<Sent> {
    let object = body.as_object()?;
    (object.get("v")?.as_f64() == Some(1.0)).then_some(())?;
    let data_dir = object.get("dataDir")?.as_str()?;
    (1..=4096).contains(&length(data_dir)).then_some(())?;
    Some(Sent {
        data_dir: data_dir.to_owned(),
        conversations: object
            .get("conversations")?
            .as_array()
            .filter(|list| list.len() <= CONVERSATIONS_MAX)?
            .iter()
            .map(conversation)
            .collect::<Option<_>>()?,
    })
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

const FLOOR: &str = "This server cannot make a room whose sender narrows its audience yet.";
const SECTIONS: &str =
    "This server cannot read which departments it has, so it cannot make a room in one.";
const SHORT_THREAD: &str = "This server cannot make a room whose conversation has an ID of fewer than 8 or more than 128 characters.";
const ROOMS: &str = "This server cannot add rows to a room's conversation yet unless the room lists its conversations.";
const PATHS: &str = "This server cannot move the paths in these rows from the sender's folder to its own yet: a row names attachments in its text, which Node reads as Markdown, or a folder is a Windows one.";
const REPEATED: &str =
    "This server cannot add a send that names a conversation or a row twice yet.";
const NUMBERS: &str =
    "This server cannot add rows whose times are not whole numbers from a send yet.";

/// A sent row as Node's schema hands it on: the id and time first, the rest as sent, its routine owner's tag dropped.
fn arriving(row: &Value) -> Option<Value> {
    let object = row.as_object()?;
    let mut out = serde_json::Map::new();
    for key in ["id", "at"] {
        out.insert(key.into(), object.get(key)?.clone());
    }
    for (key, value) in object {
        if !matches!(key.as_str(), "id" | "at" | "ownerRoutineId") {
            out.insert(key.clone(), value.clone());
        }
    }
    Some(Value::Object(out))
}

fn whole(value: &Value) -> Option<u64> {
    value.as_u64()
}

fn moves_to_top(row: &Value) -> bool {
    if row["role"] == "user" {
        return !truthy(row.get("peerAsk"));
    }
    row["kind"] == "text" && (row["turnTerminal"] == true || !truthy(row.get("turnId")))
}

const TASK_KEYS: [&str; 17] = [
    "threadId",
    "title",
    "createdAt",
    "titleFromFirstMessage",
    "titleMode",
    "openedBy",
    "closedBy",
    "archivedAt",
    "pinned",
    "link",
    "linkAuto",
    "lastReadMessageId",
    "pinnedMessageId",
    "routineRunId",
    "askedAt",
    "snoozedUntil",
    "outside",
];

/// Node's `carriedTask` for a bot: what a conversation carries to a computer that lacks it, never that computer's turn state.
pub fn carried_task(
    task: &Value,
    projects: &[Value],
    newest: u64,
    order: Option<u64>,
) -> Option<Value> {
    let mut carried = serde_json::Map::new();
    for key in TASK_KEYS {
        if let Some(value) = task.get(key) {
            carried.insert(key.into(), value.clone());
        }
    }
    if let Some(project) = task.get("projectId").filter(|id| truthy(Some(id)))
        && projects.iter().any(|one| one["id"] == *project)
    {
        carried.insert("projectId".into(), project.clone());
    }
    carried.insert(
        "updatedAt".into(),
        json!(whole(&task["createdAt"])?.max(newest)),
    );
    if let Some(order) = order {
        carried.insert("lastThreadOrderAt".into(), json!(order));
    }
    carried.insert("resumeCursors".into(), json!({}));
    carried.insert("unread".into(), json!(false));
    Some(Value::Object(carried))
}

/// Node's `carriedTask` for a room: the sender's keys, the newest of its creation and its rows as `updatedAt`.
pub fn carried_room_task(task: &Value, newest: u64, order: Option<u64>) -> Option<Value> {
    let mut carried = serde_json::Map::new();
    for key in made::TASK_KEYS {
        if let Some(value) = task.get(key) {
            carried.insert(key.into(), value.clone());
        }
    }
    carried.insert(
        "updatedAt".into(),
        json!(whole(&task["createdAt"])?.max(newest)),
    );
    if let Some(order) = order {
        carried.insert("lastThreadOrderAt".into(), json!(order));
    }
    Some(Value::Object(carried))
}

/// What Node's `addSentChats` does: which conversations it takes, leaves waiting or finds removed, and the rows it adds
/// to a conversation both sides have. `Unserved` when a conversation would need more than that.
pub fn decide(
    db: &Connection,
    roster: &Roster,
    sent: &Sent,
    context: &Context,
) -> io::Result<Verdict> {
    let paths = Paths::new(&sent.data_dir, context.destination);
    let mut merges = Vec::new();
    let mut messages = 0;
    let mut conversations = 0;
    let sent = sent.conversations.as_slice();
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
    let present: Vec<&str> = roster
        .bots
        .iter()
        .filter_map(|bot| bot["id"].as_str())
        .collect();
    let chief = roster.bots.iter().any(|bot| bot["chiefOfStaff"] == true);
    let mut made_rooms: Vec<Value> = Vec::new();
    let mut registered: Vec<String> = Vec::new();
    let (mut accepted, mut waiting, mut removed) = (Vec::new(), Vec::new(), Vec::new());
    for entry in sent {
        let mut made_now: Option<Made> = None;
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
            let found = roster
                .rooms
                .iter()
                .chain(&made_rooms)
                .find(|room| room["id"] == id);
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
                    let Some(info) = &entry.room_info else {
                        waiting.push(thread);
                        continue;
                    };
                    if !info
                        .members
                        .iter()
                        .any(|member| present.contains(&member.as_str()))
                        || homes.contains_key(thread)
                    {
                        waiting.push(thread);
                        continue;
                    }
                    if info.floor.is_some() {
                        return Ok(Verdict::Unserved(FLOOR));
                    }
                    if !(8..=128).contains(&thread.len()) {
                        return Ok(Verdict::Unserved(SHORT_THREAD));
                    }
                    let wants_section =
                        matches!(&info.section, Some(Value::String(name)) if !name.is_empty());
                    let Some(registered_here) =
                        context
                            .sections
                            .or(if wants_section { None } else { Some(&[]) })
                    else {
                        return Ok(Verdict::Unserved(SECTIONS));
                    };
                    let known: Vec<String> = registered_here
                        .iter()
                        .cloned()
                        .chain(registered.iter().cloned())
                        .collect();
                    let made = match made::make(
                        id,
                        thread,
                        info,
                        entry.task.as_ref(),
                        (&present, &known, chief),
                        context.now,
                    ) {
                        Ok(made) => made,
                        Err(why) => return Ok(Verdict::Unserved(why)),
                    };
                    registered.extend(made.department.clone());
                    homes.insert(thread.to_owned(), format!("group:{id}"));
                    made_rooms.push(
                        json!({"id": id, "threadId": thread, "tasks": [{"threadId": thread}]}),
                    );
                    made_now = Some(made);
                    let tasks: Vec<&str> = entry.task_thread.as_deref().into_iter().collect();
                    (
                        format!("group:{id}"),
                        room_yields(id, false, &tasks, thread),
                    )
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
            let fresh = !homes.contains_key(&at) && is_task && held_ids(db, &at)?.is_empty();
            if homes.get(&at) != Some(&owner) && !fresh {
                continue;
            }
            let Some(mut rows) = entry.rows.iter().map(arriving).collect::<Option<Vec<_>>>() else {
                return Ok(Verdict::Unserved(NUMBERS));
            };
            if let Some(owner) = context.owner {
                for row in &mut rows {
                    if let Some(own) = stamped(row, owner) {
                        *row = own;
                    }
                }
            }
            let (held, held_leaf) = rows::held(db, &at)?;
            let merged = merge_thread(&rows, entry.leaf.as_deref(), &held, held_leaf.as_deref());
            let (added, relinked, leaf) = if fresh {
                (rows, Vec::new(), entry.leaf.clone())
            } else {
                (merged.added, merged.relinked, merged.leaf)
            };
            if added.is_empty() {
                continue;
            }
            let (bot, room) = match owner.split_once(':') {
                Some(("bot", id)) => (id, false),
                Some((_, id)) => (id, true),
                None => unreachable!("an owner names its kind"),
            };
            if room {
                let tasks = roster
                    .rooms
                    .iter()
                    .chain(&made_rooms)
                    .find(|candidate| candidate["id"] == bot)
                    .map_or(0, |found| task_threads(found).len());
                if tasks == 0 {
                    return Ok(Verdict::Unserved(ROOMS));
                }
            }
            let mut added = added;
            let ids: HashSet<&str> = added.iter().filter_map(|row| row["id"].as_str()).collect();
            if ids.len() < added.len() || merges.iter().any(|merge: &Merge| merge.thread == at) {
                return Ok(Verdict::Unserved(REPEATED));
            }
            match &paths {
                Err(_) => return Ok(Verdict::Unserved(PATHS)),
                Ok(Some(paths)) => {
                    for row in &mut added {
                        if paths.message(row).is_err() {
                            return Ok(Verdict::Unserved(PATHS));
                        }
                    }
                }
                Ok(None) => {}
            }
            let Some(times) = added
                .iter()
                .map(|row| whole(&row["at"]))
                .collect::<Option<Vec<_>>>()
            else {
                return Ok(Verdict::Unserved(NUMBERS));
            };
            let mut order = None;
            for row in added.iter().filter(|row| moves_to_top(row)) {
                let Some(at) = whole(
                    row.get("turnCompletedAt")
                        .filter(|at| !at.is_null())
                        .unwrap_or(&row["at"]),
                ) else {
                    return Ok(Verdict::Unserved(NUMBERS));
                };
                order = order.max(Some(at));
            }
            let newest = times.into_iter().max().unwrap_or(0);
            let task = if fresh {
                let Some(task) = entry.task.as_ref().and_then(|task| {
                    if room {
                        return carried_room_task(task, newest, order);
                    }
                    let bot = roster.bots.iter().find(|candidate| candidate["id"] == bot);
                    let projects = bot.map_or(&[][..], |bot| array(bot, "projects"));
                    carried_task(task, projects, newest, order)
                }) else {
                    return Ok(Verdict::Unserved(NUMBERS));
                };
                conversations += 1;
                Some(task)
            } else {
                None
            };
            messages += added.iter().filter(|row| row["kind"] == "text").count();
            merges.push(Merge {
                bot: bot.to_owned(),
                room,
                thread: at.clone(),
                newest,
                order,
                relinked,
                leaf,
                added,
                task,
                outside: !fresh
                    && !room
                    && entry
                        .task
                        .as_ref()
                        .is_some_and(|task| truthy(task.get("outside"))),
                made: made_now.take(),
            });
        }
        if let Some(made) = made_now.take() {
            merges.push(Merge {
                bot: entry.room.clone().unwrap_or_default(),
                room: true,
                thread: thread.to_owned(),
                added: Vec::new(),
                relinked: Vec::new(),
                leaf: None,
                newest: 0,
                order: None,
                task: None,
                outside: false,
                made: Some(made),
            });
        }
        accepted.push(thread);
    }
    let result = json!({
        "conversations": conversations,
        "messages": messages,
        "accepted": accepted,
        "waiting": waiting,
        "removed": removed,
    });
    Ok(if merges.is_empty() {
        Verdict::Nothing(result)
    } else {
        Verdict::Writes(merges, result)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db(rows: &[(&str, &str)]) -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE messages (thread_id TEXT, id TEXT, at INTEGER, role TEXT, json TEXT);
             CREATE TABLE thread_state (thread_id TEXT PRIMARY KEY, active_leaf_id TEXT);",
        )
        .unwrap();
        for (thread, id) in rows {
            db.execute(
                "INSERT INTO messages VALUES (?1, ?2, 1, 'bot', ?3)",
                [thread, id, json!({"id": id, "at": 1}).to_string().as_str()],
            )
            .unwrap();
        }
        db
    }

    fn one(body: Value) -> Sent {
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
            &Context {
                owner: None,
                destination: "/x",
                sections: None,
                now: 0,
            },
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
        let Verdict::Writes(merges, answer) = decided(&held, mine("t1", &["a", "c"])) else {
            panic!("nothing");
        };
        assert_eq!(merges[0].added.len(), 1);
        assert_eq!(answer["accepted"], json!(["t1"]));
    }

    #[test]
    fn a_row_or_a_conversation_named_twice_is_refused_before_anything_is_written() {
        let Verdict::Unserved(why) = decided(&[("t1", "a")], mine("t1", &["b", "b"])) else {
            panic!("served");
        };
        assert_eq!(why, REPEATED);
        let (bots, rooms) = roster();
        let twice = sent(&json!({"v": 1, "dataDir": "/x",
            "conversations": [mine("t1", &["b"]), mine("t1", &["b"])]}))
        .unwrap();
        let verdict = decide(
            &db(&[("t1", "a")]),
            &Roster {
                bots: &bots,
                rooms: &rooms,
            },
            &twice,
            &Context {
                owner: None,
                destination: "/x",
                sections: None,
                now: 0,
            },
        )
        .unwrap();
        assert!(matches!(verdict, Verdict::Unserved(why) if why == REPEATED));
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

    fn in_rooms(body: Value) -> Verdict {
        let bots = [json!({"id": "b1", "threadId": "t1", "tasks": []})];
        let rooms = [
            json!({"id": "r1", "threadId": "rt1", "tasks": [{"threadId": "rt1"}, {"threadId": "rt2"}]}),
            json!({"id": "r2", "threadId": "bt1", "busyBotId": "b1", "tasks": [{"threadId": "bt1"}]}),
            json!({"id": "r3", "threadId": "lt1"}),
        ];
        decide(
            &db(&[("rt1", "a"), ("bt1", "a"), ("lt1", "a")]),
            &Roster {
                bots: &bots,
                rooms: &rooms,
            },
            &one(body),
            &Context {
                owner: None,
                destination: "/x",
                sections: None,
                now: 0,
            },
        )
        .unwrap()
    }

    fn of_room(room: &str, thread: &str) -> Value {
        json!({"room": room, "threadId": thread, "task": null, "rows": [{"id": "a", "at": 1}, {"id": "z", "at": 2}], "leaf": null, "sent": false})
    }

    #[test]
    fn a_room_that_lists_conversations_takes_rows_where_the_folder_keeps_thread_rows() {
        let Verdict::Writes(merges, _) = in_rooms(of_room("r1", "rt1")) else {
            panic!("writes");
        };
        assert!(merges[0].room && merges[0].bot == "r1" && !merges[0].outside);
        assert!(matches!(in_rooms(of_room("r3", "lt1")), Verdict::Unserved(why) if why == ROOMS));
        let mut fresh = of_room("r1", "rt9");
        fresh["task"] = json!({"threadId": "rt9", "createdAt": 1, "pinned": false, "junk": 1});
        let Verdict::Writes(merges, answer) = in_rooms(fresh) else {
            panic!("makes");
        };
        assert_eq!(answer["conversations"], 1);
        assert_eq!(
            serde_json::to_string(merges[0].task.as_ref().unwrap()).unwrap(),
            r#"{"threadId":"rt9","createdAt":1,"pinned":false,"updatedAt":2}"#
        );
    }

    #[test]
    fn a_room_whose_turn_is_running_waits() {
        let Verdict::Nothing(answer) = in_rooms(of_room("r2", "bt1")) else {
            panic!("waits");
        };
        assert_eq!(answer["waiting"], json!(["bt1"]));
    }

    #[test]
    fn a_conversation_not_yet_here_adds_only_with_a_task() {
        let mut fresh = mine("t9", &["a"]);
        assert!(matches!(decided(&[], fresh.clone()), Verdict::Nothing(_)));
        fresh["task"] = json!({"threadId": "t9", "createdAt": 1});
        let Verdict::Writes(merges, answer) = decided(&[], fresh.clone()) else {
            panic!("makes");
        };
        assert_eq!(answer["conversations"], 1);
        assert_eq!(merges[0].task.as_ref().unwrap()["threadId"], "t9");
        fresh["sent"] = json!(true);
        let Verdict::Nothing(answer) = decided(&[], fresh) else {
            panic!("adds");
        };
        assert_eq!(answer["removed"], json!(["t9"]));
    }

    #[test]
    fn a_carried_task_keeps_what_the_sender_names_and_nothing_of_its_turns() {
        let task = json!({"threadId": "t", "title": null, "createdAt": 5, "busy": true, "resumeCursors": {"a": 1}, "unread": true,
            "projectId": "p", "outside": true, "other": 1, "pinned": false});
        let kept = carried_task(&task, &[json!({"id": "p"})], 9, Some(7)).unwrap();
        assert_eq!(
            serde_json::to_string(&kept).unwrap(),
            r#"{"threadId":"t","title":null,"createdAt":5,"pinned":false,"outside":true,"projectId":"p","updatedAt":9,"lastThreadOrderAt":7,"resumeCursors":{},"unread":false}"#
        );
        let early = carried_task(
            &json!({"threadId": "t", "createdAt": 20, "projectId": "q"}),
            &[json!({"id": "p"})],
            9,
            None,
        )
        .unwrap();
        assert_eq!(early["updatedAt"], 20);
        assert!(early.get("projectId").is_none() && early.get("lastThreadOrderAt").is_none());
        assert!(carried_task(&json!({"createdAt": 1.5}), &[], 1, None).is_none());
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
