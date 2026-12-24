//! What a move reads of a conversation: each conversation's newest row and settings, its ids, its rows by page, and a check of ids.

use super::bodies::{VERIFY_IDS, Verify};
use super::rows::{self, Links};
use super::transcript::row_names;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::io;

const ROOM_NAME_MAX: usize = 100;
const ROOM_MEMBERS_MAX: usize = 200;
const ROOM_BULLETIN_MAX: usize = 12_000;

pub(super) fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|number| number != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

pub(super) fn array<'a>(record: &'a Value, key: &str) -> &'a [Value] {
    record[key].as_array().map_or(&[], Vec::as_slice)
}

/// A room's conversations: its threads, or its one conversation when it has none. Direct rooms have none.
fn room_threads(room: &Value) -> Vec<&str> {
    if room["dm"] == true {
        return Vec::new();
    }
    let tasks = array(room, "tasks");
    if tasks.is_empty() {
        return room["threadId"].as_str().into_iter().collect();
    }
    tasks
        .iter()
        .filter_map(|task| task["threadId"].as_str())
        .collect()
}

/// A bot's conversations: its main one and its threads.
fn bot_threads(bot: &Value) -> Vec<&str> {
    bot["threadId"]
        .as_str()
        .into_iter()
        .chain(
            array(bot, "tasks")
                .iter()
                .filter_map(|task| task["threadId"].as_str()),
        )
        .collect()
}

/// The roster a request reads.
pub struct Roster<'a> {
    pub bots: &'a [Value],
    pub rooms: &'a [Value],
}

pub enum Owner<'a> {
    Bot(&'a Value),
    Room(&'a Value),
}

impl Roster<'_> {
    pub fn owner(&self, thread: &str) -> Option<Owner<'_>> {
        self.bots
            .iter()
            .find(|bot| bot_threads(bot).contains(&thread))
            .map(Owner::Bot)
            .or_else(|| {
                self.rooms
                    .iter()
                    .find(|room| room_threads(room).contains(&thread))
                    .map(Owner::Room)
            })
    }

    fn links(&self, db: &Connection, thread: &str) -> io::Result<Links> {
        Ok(rows::links(db, thread)?.unwrap_or_else(rows::no_links))
    }
}

fn pick(source: &Value, keys: &[&str]) -> Map<String, Value> {
    keys.iter()
        .filter_map(|key| {
            source
                .get(*key)
                .map(|value| ((*key).to_owned(), value.clone()))
        })
        .collect()
}

fn bot_task<'a>(bot: &'a Value, thread: &str) -> Option<&'a Value> {
    array(bot, "tasks")
        .iter()
        .find(|task| task["threadId"] == thread)
}

fn room_task<'a>(room: &'a Value, thread: &str) -> Option<&'a Value> {
    array(room, "tasks")
        .iter()
        .find(|task| task["threadId"] == thread)
}

/// A conversation's own settings a move carries. Custom approval never leaves the computer that granted it.
fn settings(owner: &Owner, thread: &str) -> Value {
    match owner {
        Owner::Bot(bot) => {
            let mut out = bot_task(bot, thread)
                .map(|task| {
                    pick(
                        task,
                        &[
                            "modelSelection",
                            "approvalMode",
                            "autoApprove",
                            "snoozedUntil",
                            "projectId",
                        ],
                    )
                })
                .unwrap_or_default();
            if out.get("approvalMode") == Some(&json!("custom")) {
                out.remove("approvalMode");
                out.remove("autoApprove");
            }
            Value::Object(out)
        }
        Owner::Room(room) => {
            let mut out = Map::new();
            if let Some(minutes) =
                room_task(room, thread).and_then(|task| task.get("turnTimeoutMinutes"))
            {
                out.insert("turnTimeoutMinutes".into(), minutes.clone());
            }
            if truthy(room.get("audienceFloor")) {
                out.insert("audienceFloor".into(), room["audienceFloor"].clone());
            }
            Value::Object(out)
        }
    }
}

struct Head<'a> {
    owner: Owner<'a>,
    thread: String,
    last: i64,
    last_id: String,
    busy: bool,
}

fn heads<'a>(
    db: &Connection,
    roster: &Roster<'a>,
    only: Option<&str>,
) -> io::Result<Vec<Head<'a>>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |owner: Owner<'a>, thread: &str, busy: bool| -> io::Result<()> {
        if seen.contains(thread) {
            return Ok(());
        }
        if let Some((last, last_id)) = rows::head(db, thread)? {
            seen.insert(thread.to_owned());
            out.push(Head {
                owner,
                thread: thread.to_owned(),
                last,
                last_id,
                busy,
            });
        }
        Ok(())
    };
    for bot in roster
        .bots
        .iter()
        .filter(|bot| only.is_none_or(|id| bot["id"] == id))
    {
        if let Some(thread) = bot["threadId"].as_str() {
            add(Owner::Bot(bot), thread, truthy(bot.get("busy")))?;
        }
        for task in array(bot, "tasks") {
            if let Some(thread) = task["threadId"].as_str() {
                add(Owner::Bot(bot), thread, truthy(task.get("busy")))?;
            }
        }
    }
    if only.is_none() {
        for room in roster.rooms {
            for thread in room_threads(room) {
                add(Owner::Room(room), thread, truthy(room.get("busyBotId")))?;
            }
        }
    }
    Ok(out)
}

/// GET /api/cloud-send/chats: every conversation with stored rows, its newest row and settings, and the rooms with none.
pub fn conversations(
    db: &Connection,
    roster: &Roster<'_>,
    data_dir: &str,
    only: Option<&str>,
) -> io::Result<(Value, Vec<String>)> {
    let found = heads(db, roster, only)?;
    let listed: HashSet<&str> = found.iter().map(|head| head.thread.as_str()).collect();
    let empty: Vec<Value> = if only.is_some() {
        Vec::new()
    } else {
        roster
            .rooms
            .iter()
            .filter(|room| room["dm"] != true && room_threads(room).iter().all(|thread| !listed.contains(thread)))
            .map(|room| json!({"room": room["id"], "threadId": room["threadId"], "members": room["memberIds"].as_array().cloned().unwrap_or_default()}))
            .collect()
    };
    let list = found
        .iter()
        .map(|head| {
            let mut entry = Map::new();
            match &head.owner {
                Owner::Bot(bot) => entry.insert("bot".into(), bot["id"].clone()),
                Owner::Room(room) => entry.insert("room".into(), room["id"].clone()),
            };
            entry.insert("threadId".into(), json!(head.thread));
            entry.insert("last".into(), json!(head.last));
            entry.insert("lastId".into(), json!(head.last_id));
            entry.insert("busy".into(), json!(head.busy));
            entry.insert("settings".into(), settings(&head.owner, &head.thread));
            Value::Object(entry)
        })
        .collect::<Vec<_>>();
    let threads = found.iter().map(|head| head.thread.clone()).collect();
    Ok((
        json!({"v": 1, "dataDir": data_dir, "conversations": list, "rooms": empty}),
        threads,
    ))
}

/// A move's manifest: each conversation with stored rows, how many it has, its newest row, its active leaf and its settings.
pub fn manifest_conversations(
    db: &Connection,
    roster: &Roster<'_>,
    only: Option<&str>,
) -> io::Result<Vec<Value>> {
    let mut out = Vec::new();
    for head in heads(db, roster, only)? {
        let rows: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE thread_id = ?1",
                [&head.thread],
                |row| row.get(0),
            )
            .map_err(io::Error::other)?;
        let kept: Option<String> = db
            .query_row(
                "SELECT active_leaf_id FROM thread_state WHERE thread_id = ?1",
                [&head.thread],
                |row| row.get(0),
            )
            .optional()
            .map_err(io::Error::other)?
            .flatten();
        let mut entry = Map::new();
        entry.insert("threadId".into(), json!(head.thread));
        match &head.owner {
            Owner::Bot(bot) => entry.insert("bot".into(), bot["id"].clone()),
            Owner::Room(room) => entry.insert("room".into(), room["id"].clone()),
        };
        entry.insert("rows".into(), json!(rows));
        entry.insert("newest".into(), json!(head.last_id));
        entry.insert("leaf".into(), json!(kept.unwrap_or(head.last_id.clone())));
        entry.insert("settings".into(), settings(&head.owner, &head.thread));
        out.push(Value::Object(entry));
    }
    Ok(out)
}

/// The stored attachment names the rows of these conversations name, in the order Node lists them.
pub fn attachment_names(
    db: &Connection,
    threads: &[String],
    data_dir: &str,
) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    for thread in threads {
        for row in rows::naming_attachments(db, thread)? {
            for name in row_names(&row, data_dir) {
                if seen.insert(name.clone()) {
                    names.push(name);
                }
            }
        }
    }
    Ok(names)
}

/// GET /api/cloud-send/chats/ids; None when no bot or room here has the conversation.
pub fn ids(db: &Connection, roster: &Roster, thread: &str, from: f64) -> io::Result<Option<Value>> {
    if roster.owner(thread).is_none()
        || !(from >= 0.0 && from.fract() == 0.0 && from <= 9_007_199_254_740_991.0)
    {
        return Ok(None);
    }
    let from = from as usize;
    let links = roster.links(db, thread)?;
    let path = links.path();
    let window = |list: &[String]| {
        list.iter()
            .skip(from)
            .take(VERIFY_IDS)
            .cloned()
            .collect::<Vec<_>>()
    };
    Ok(Some(
        json!({"v": 1, "ids": window(&links.ids), "path": window(&path), "leaf": path.last(),
        "more": from + VERIFY_IDS < links.ids.len().max(path.len())}),
    ))
}

fn units_prefix(text: &str, units: usize) -> io::Result<String> {
    let mut taken = 0;
    let mut out = String::new();
    for character in text.chars() {
        taken += character.len_utf16();
        if taken > units {
            if taken - character.len_utf16() < units {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "text Node would cut inside a surrogate pair",
                ));
            }
            break;
        }
        out.push(character);
    }
    Ok(out)
}

fn sent_room(room: &Value) -> io::Result<Value> {
    let mut out = pick(
        room,
        &[
            "defaultResponder",
            "section",
            "setupCompletedAt",
            "setupSkippedAt",
            "audienceFloor",
        ],
    );
    let name = units_prefix(room["name"].as_str().unwrap_or(""), ROOM_NAME_MAX)?;
    out.insert(
        "name".into(),
        json!(if name.is_empty() {
            "Room".to_owned()
        } else {
            name
        }),
    );
    out.insert(
        "memberIds".into(),
        Value::Array(
            array(room, "memberIds")
                .iter()
                .take(ROOM_MEMBERS_MAX)
                .cloned()
                .collect(),
        ),
    );
    out.insert(
        "bulletin".into(),
        json!(units_prefix(
            room["bulletin"].as_str().unwrap_or(""),
            ROOM_BULLETIN_MAX
        )?),
    );
    Ok(Value::Object(out))
}

/// GET /api/cloud-send/chats/rows; None when no bot or room here has the conversation or `after` is not a whole number.
pub fn page(
    db: &Connection,
    roster: &Roster,
    data_dir: &str,
    thread: &str,
    after: f64,
    after_id: Option<&str>,
) -> io::Result<Option<Value>> {
    let Some(owner) = roster.owner(thread) else {
        return Ok(None);
    };
    if !(after >= 0.0 && after.fract() == 0.0 && after <= 9_007_199_254_740_991.0) {
        return Ok(None);
    }
    let path = roster.links(db, thread)?.path();
    let page = rows::page(db, thread, after as i64, after_id, &path)?;
    let mut out = Map::new();
    out.insert("v".into(), json!(1));
    match &owner {
        Owner::Bot(bot) => {
            out.insert("bot".into(), bot["id"].clone());
            let task = bot_task(bot, thread).map(|task| {
                let mut kept = task.as_object().cloned().unwrap_or_default();
                for key in ["busy", "activity", "turnStartedAt", "resumeCursors"] {
                    kept.remove(key);
                }
                Value::Object(kept)
            });
            out.insert("task".into(), task.unwrap_or(Value::Null));
        }
        Owner::Room(room) => {
            out.insert("room".into(), room["id"].clone());
            out.insert("roomInfo".into(), sent_room(room)?);
            let task = room_task(room, thread).map(|task| {
                Value::Object(pick(
                    task,
                    &[
                        "threadId",
                        "title",
                        "createdAt",
                        "titleFromFirstMessage",
                        "titleMode",
                        "pinned",
                        "pinnedMessageId",
                        "turnTimeoutMinutes",
                        "openedByBotId",
                    ],
                ))
            });
            out.insert("task".into(), task.unwrap_or(Value::Null));
        }
    }
    let mut names = Vec::new();
    for row in &page.rows {
        for name in row_names(row, data_dir) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    out.insert("threadId".into(), json!(thread));
    out.insert("rows".into(), Value::Array(page.rows));
    out.insert("leaf".into(), json!(page.leaf));
    out.insert("last".into(), json!(page.last));
    out.insert("lastId".into(), json!(page.last_id));
    out.insert("more".into(), json!(page.more));
    out.insert("restarted".into(), json!(page.restarted));
    out.insert("attachments".into(), json!(names));
    Ok(Some(Value::Object(out)))
}

/// The owner of this place as the owner's own session is: their person key, and the name their lines read as.
pub struct Person {
    pub person: String,
    pub name: String,
}

/// Security invariant: only a user line nobody else's words or no automation made. A peer's ask or aside, a line a script
/// or an outside interface relayed, and a routine's, webhook's or app event's own prompt are never the owner's.
fn own_line(row: &Value) -> bool {
    let text = row["text"].as_str().unwrap_or("");
    row["role"] == "user"
        && ["sender", "peerAsk", "aside", "relayed"]
            .iter()
            .all(|key| !truthy(row.get(*key)))
        && row["via"] != "api"
        && !(text.starts_with("[Scheduled routine \"") || text.starts_with("[Routine \""))
        && !text.contains("[UNTRUSTED WEBHOOK EVENT DATA]")
        && !text.contains("[UNTRUSTED APP EVENT DATA]")
}

/// Security invariant: a card counts as the owner's only when the owner answered it in that computer's own window.
fn window_card(row: &Value) -> Option<&Value> {
    row.get("card")
        .filter(|card| truthy(Some(card)) && answered_in_window(card))
}

/// A line a person wrote, or a card a person answered in that computer's own window, that carries no owner yet.
pub fn unstamped(row: &Value) -> bool {
    own_line(row) || window_card(row).is_some()
}

/// The row as My Cloud keeps it when it is the owner's own; none when it is someone else's, an automation's, or carries them already.
pub fn stamped(row: &Value, owner: &Person) -> Option<Value> {
    let (line, card) = (own_line(row), window_card(row));
    if !line && card.is_none() {
        return None;
    }
    let mut out = row.clone();
    if line {
        out["sender"] = json!({"name": owner.name, "id": owner.person});
    }
    if let Some(card) = card {
        let mut answered_by =
            json!({"kind": "session", "name": owner.name, "person": owner.person});
        if let Some(via) = card["answeredBy"]
            .get("via")
            .filter(|via| truthy(Some(via)))
        {
            answered_by["via"] = via.clone();
        }
        let mut card = card.clone();
        card["answeredBy"] = answered_by;
        out["card"] = card;
    }
    Some(out)
}

/// The rows the owner's own session would stamp as theirs among these, as they would be stamped, in the order Node patches
/// them: each conversation's rows by id in chunks of 200.
pub fn stamped_held(
    db: &Connection,
    roster: &Roster,
    asked: &[(String, Vec<String>)],
    owner: &Person,
) -> io::Result<Vec<(String, Value)>> {
    let mut out = Vec::new();
    let mut done = HashSet::new();
    for (thread, ids) in asked {
        let Some(_) = roster.owner(thread) else {
            continue;
        };
        let mut seen = HashSet::new();
        let named: Vec<&String> = ids.iter().filter(|id| seen.insert(*id)).collect();
        for chunk in named.chunks(200) {
            let mut chunk: Vec<String> = chunk.iter().map(|id| (*id).clone()).collect();
            chunk.sort();
            for row in rows::stored(db, thread, &chunk, true)? {
                if let Some(own) = stamped(&row, owner)
                    && done.insert((thread.clone(), own["id"].as_str().unwrap_or("").to_owned()))
                {
                    out.push((thread.clone(), own));
                }
            }
        }
    }
    Ok(out)
}

fn answered_in_window(card: &Value) -> bool {
    let by = &card["answeredBy"];
    let answered = truthy(card.get("answered"))
        && card["answered"] != "unavailable"
        && card["dismissed"] != true
        && card["autoApplied"] != true;
    let person = by["kind"] != "bot" && (answered || truthy(card.get("answeredText")));
    person && (!truthy(card.get("answeredBy")) || by["kind"] == "loopback")
}

fn in_order(path: &[String], after: Option<&str>, ids: &[String]) -> (bool, Option<String>) {
    let mut at = match after {
        None => 0,
        Some(id) => match path.iter().position(|candidate| candidate == id) {
            Some(index) => index + 1,
            None => return (false, None),
        },
    };
    let mut last = after.map(str::to_owned);
    for id in ids {
        let Some(found) = path.iter().skip(at).position(|candidate| candidate == id) else {
            return (false, last);
        };
        at += found + 1;
        last = Some(id.clone());
    }
    (true, last)
}

/// POST /api/cloud-send/chats/verify: which of the ids this side lacks, how many of a bot conversation's lines of its owner's
/// do not carry the owner yet (`stamps`), and whether a visible path holds here, in order.
pub fn verify(
    db: &Connection,
    roster: &Roster,
    asked: &[Verify],
    stamps: bool,
) -> io::Result<Value> {
    let mut out = Vec::new();
    for entry in asked {
        let links = roster.links(db, &entry.thread)?;
        let held: Vec<String> = entry
            .ids
            .iter()
            .filter(|id| links.parent.contains_key(*id))
            .cloned()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let counted = stamps
            && matches!(roster.owner(&entry.thread), Some(Owner::Bot(_)))
            && !held.is_empty();
        let unstamped = if counted {
            rows::stored(db, &entry.thread, &held, true)?
                .iter()
                .filter(|row| unstamped(row))
                .count()
        } else {
            0
        };
        let mut answer = Map::new();
        answer.insert("threadId".into(), json!(entry.thread));
        answer.insert(
            "missing".into(),
            json!(
                entry
                    .ids
                    .iter()
                    .filter(|id| !links.parent.contains_key(*id))
                    .collect::<Vec<_>>()
            ),
        );
        answer.insert("unstamped".into(), json!(unstamped));
        if let Some(check) = &entry.path {
            let visible = links.path();
            let (holds, at) = in_order(&visible, check.after.as_deref(), &check.ids);
            let mut path = Map::new();
            path.insert("holds".into(), json!(holds));
            path.insert("at".into(), json!(at));
            if check.last {
                path.insert("leaf".into(), json!(visible.last()));
                path.insert("length".into(), json!(visible.len()));
            }
            answer.insert("path".into(), Value::Object(path));
        }
        out.push(Value::Object(answer));
    }
    Ok(json!({"v": 1, "conversations": out}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner() -> Person {
        Person {
            person: "p_o".into(),
            name: "O".into(),
        }
    }

    #[test]
    fn only_the_owners_own_lines_and_window_answers_carry_the_owner() {
        let line = json!({"id": "a", "role": "user", "text": "hi", "sender": ""});
        let own = stamped(&line, &owner()).unwrap();
        assert_eq!(
            own.to_string(),
            r#"{"id":"a","role":"user","text":"hi","sender":{"name":"O","id":"p_o"}}"#
        );
        assert!(stamped(&own, &owner()).is_none());
        for other in [
            json!({"role": "user", "text": "x", "peerAsk": {"botId": "b"}}),
            json!({"role": "user", "text": "x", "via": "api"}),
            json!({"role": "user", "text": "[Routine \"r\"] go"}),
            json!({"role": "bot", "text": "x"}),
            json!({"role": "bot", "card": {"answered": "allow", "answeredBy": {"kind": "bot"}}}),
            json!({"role": "bot", "card": {"answered": "allow", "autoApplied": true}}),
            json!({"role": "bot", "card": {"answered": "allow", "answeredBy": {"kind": "session"}}}),
        ] {
            assert!(stamped(&other, &owner()).is_none(), "{other}");
        }
        let card = json!({"role": "bot", "card": {"answeredText": "y", "answeredBy": {"kind": "loopback", "via": "phone"}}});
        assert_eq!(
            stamped(&card, &owner()).unwrap()["card"].to_string(),
            r#"{"answeredText":"y","answeredBy":{"kind":"session","name":"O","person":"p_o","via":"phone"}}"#
        );
    }
}
