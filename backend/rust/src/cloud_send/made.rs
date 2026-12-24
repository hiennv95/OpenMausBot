//! A room a send makes: Node's `openRoom` and `Store.createGroup`, as the record it keeps and the first task.

use crate::js_data;
use serde_json::{Map, Value, json};

pub const TASK_KEYS: [&str; 9] = [
    "threadId",
    "title",
    "createdAt",
    "titleFromFirstMessage",
    "titleMode",
    "pinned",
    "pinnedMessageId",
    "turnTimeoutMinutes",
    "openedByBotId",
];
const SECTION_MAX: usize = 60;

pub const SPLIT_SECTION: &str =
    "This server cannot make a room whose department name Node would cut inside a character.";
pub const DEPARTMENT: &str =
    "This server cannot register a department whose name has spaces Node and it trim differently.";
pub const CHIEFS: &str = "This server cannot make a room in a new department while a bot is Chief of Staff, which Node may put in charge of it.";
pub const TASK_THREAD: &str =
    "This server cannot make a room whose sent task names another thread than the conversation.";

/// What a sender says of a room, as Node's `SentRoom`.
pub struct RoomInfo {
    pub name: String,
    pub bulletin: String,
    pub members: Vec<String>,
    pub responder: Option<Value>,
    pub section: Option<Value>,
    pub set_up: bool,
    pub floor: Option<Value>,
}

/// A room as Node's `createGroup` makes it, and the first task it keeps; the room is as it is stored, without its tasks.
pub struct Made {
    pub room: Map<String, Value>,
    pub task: Map<String, Value>,
    /// The task as `createGroup` first makes it, which open apps are told of before the sent task's keys are put on it.
    pub untitled: Map<String, Value>,
    /// A department this room's name adds to the registered ones.
    pub department: Option<String>,
    pub created_at: u64,
}

/// Node's `normalizeGroupDefaultResponder` for a room that is not a direct chat.
pub fn responder(value: Option<&Value>, members: &[String]) -> Value {
    fn has<'a>(id: Option<&'a Value>, members: &[String]) -> Option<&'a str> {
        id.and_then(Value::as_str)
            .filter(|id| members.iter().any(|member| member == id))
    }
    if let Some(Value::Object(candidate)) = value {
        match candidate.get("kind").and_then(Value::as_str) {
            Some("everyone") => return json!({ "kind": "everyone" }),
            Some("mentions") => return json!({ "kind": "mentions" }),
            Some("auto") => {
                return match has(candidate.get("fallbackBotId"), members) {
                    Some(bot) => json!({ "kind": "auto", "fallbackBotId": bot }),
                    None => json!({ "kind": "auto" }),
                };
            }
            Some("member") => {
                if let Some(bot) = has(candidate.get("botId"), members) {
                    return json!({ "kind": "member", "botId": bot });
                }
            }
            _ => {}
        }
    }
    match members.first() {
        None => json!({ "kind": "mentions" }),
        Some(first) => json!({ "kind": "member", "botId": first }),
    }
}

/// `text.slice(0, 60)` as JavaScript counts it; None when it would cut a character in two.
fn sliced(text: &str) -> Option<String> {
    let mut taken = 0;
    let mut out = String::new();
    for character in text.chars() {
        let width = character.len_utf16();
        if taken + width > SECTION_MAX {
            if taken < SECTION_MAX {
                return None;
            }
            break;
        }
        taken += width;
        out.push(character);
    }
    Some(out)
}

/// Node's `openRoom`: `bots` are the ids of the bots this server has, `known` the departments it has registered, `chief` whether
/// one of its bots is Chief of Staff.
pub fn make(
    id: &str,
    thread: &str,
    info: &RoomInfo,
    task: Option<&Value>,
    (bots, known, chief): (&[&str], &[String], bool),
    now: u64,
) -> Result<Made, &'static str> {
    let members: Vec<String> = info
        .members
        .iter()
        .filter(|member| bots.contains(&member.as_str()))
        .cloned()
        .collect();
    let section = match &info.section {
        Some(Value::String(text)) => {
            Some(sliced(text).ok_or(SPLIT_SECTION)?).filter(|text| !text.is_empty())
        }
        _ => None,
    };
    let key = section.as_deref().map_or("", js_data::trim);
    let department =
        (!key.is_empty() && !known.iter().any(|name| name == key)).then(|| key.to_owned());
    if let Some(name) = &department {
        if name != name.trim() {
            return Err(DEPARTMENT);
        }
        if chief {
            return Err(CHIEFS);
        }
    }
    let mut first = Map::new();
    first.insert("threadId".into(), json!(thread));
    first.insert("title".into(), json!("New task"));
    first.insert("createdAt".into(), json!(now));
    first.insert("updatedAt".into(), json!(now));
    let untitled = first.clone();
    if let Some(sent) = task {
        if sent["threadId"] != thread {
            return Err(TASK_THREAD);
        }
        for key in TASK_KEYS {
            if let Some(value) = sent.get(key) {
                first.insert(key.into(), value.clone());
            }
        }
    }
    let mut room = Map::new();
    room.insert("id".into(), json!(id));
    room.insert("threadId".into(), json!(thread));
    room.insert("name".into(), json!(info.name));
    room.insert("memberIds".into(), json!(members));
    room.insert(
        "defaultResponder".into(),
        responder(info.responder.as_ref(), &members),
    );
    room.insert("bulletin".into(), json!(info.bulletin));
    room.insert("unread".into(), json!(false));
    room.insert("createdAt".into(), json!(now));
    if let Some(section) = &section {
        room.insert("section".into(), json!(section));
    }
    room.insert(
        "setupCompletedAt".into(),
        if info.set_up { json!(now) } else { Value::Null },
    );
    room.insert("setupSkippedAt".into(), Value::Null);
    if let Some(floor) = &info.floor {
        room.insert("audienceFloor".into(), floor.clone());
    }
    Ok(Made {
        room,
        task: first,
        untitled,
        department,
        created_at: now,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(responder: Value, section: Value) -> RoomInfo {
        RoomInfo {
            name: "R".into(),
            bulletin: String::new(),
            members: vec!["a".into(), "ghost".into(), "b".into()],
            responder: Some(responder),
            section: Some(section),
            set_up: true,
            floor: None,
        }
    }

    #[test]
    fn the_responder_is_what_the_members_allow() {
        let members = ["a".to_owned(), "b".to_owned()];
        assert_eq!(
            responder(Some(&json!({"kind": "member", "botId": "b"})), &members),
            json!({"kind": "member", "botId": "b"})
        );
        assert_eq!(
            responder(Some(&json!({"kind": "member", "botId": "x"})), &members),
            json!({"kind": "member", "botId": "a"})
        );
        assert_eq!(
            responder(
                Some(&json!({"kind": "auto", "fallbackBotId": "x"})),
                &members
            ),
            json!({"kind": "auto"})
        );
        assert_eq!(
            responder(Some(&json!("everyone")), &[]),
            json!({"kind": "mentions"})
        );
        assert_eq!(
            responder(None, &members),
            json!({"kind": "member", "botId": "a"})
        );
    }

    #[test]
    fn a_room_keeps_its_members_here_and_registers_a_new_department_once() {
        let made = make(
            "r",
            "t",
            &info(json!({"kind": "everyone"}), json!("  Ops ")),
            None,
            (&["a", "b"], &[], false),
            7,
        )
        .unwrap();
        assert_eq!(made.room["memberIds"], json!(["a", "b"]));
        assert_eq!(made.room["section"], "  Ops ");
        assert_eq!(made.department.as_deref(), Some("Ops"));
        assert_eq!(made.room["setupCompletedAt"], 7);
        assert_eq!(made.task["title"], "New task");
        let known = ["Ops".to_owned()];
        let made = make(
            "r",
            "t",
            &info(json!(null), json!("Ops")),
            None,
            (&["a"], &known, true),
            7,
        )
        .unwrap();
        assert!(made.department.is_none());
        assert_eq!(
            make(
                "r",
                "t",
                &info(json!(null), json!("New")),
                None,
                (&["a"], &known, true),
                7
            )
            .err(),
            Some(CHIEFS)
        );
    }

    #[test]
    fn a_sent_task_replaces_the_first_one_key_by_key() {
        let sent = json!({"threadId": "t", "title": null, "createdAt": 5, "pinned": true, "turnTimeoutMinutes": 9, "junk": 1});
        let made = make(
            "r",
            "t",
            &info(json!(null), json!(5)),
            Some(&sent),
            (&["a"], &[], false),
            7,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(&made.task).unwrap(),
            r#"{"threadId":"t","title":null,"createdAt":5,"updatedAt":7,"pinned":true,"turnTimeoutMinutes":9}"#
        );
        assert!(!made.room.contains_key("section"));
        let other = json!({"threadId": "u", "createdAt": 5});
        assert_eq!(
            make(
                "r",
                "t",
                &info(json!(null), json!(5)),
                Some(&other),
                (&["a"], &[], false),
                7
            )
            .err(),
            Some(TASK_THREAD)
        );
    }

    #[test]
    fn a_department_name_is_cut_by_utf16_units() {
        let name = "x".repeat(59) + "\u{1F600}";
        assert_eq!(
            make(
                "r",
                "t",
                &info(json!(null), json!(name)),
                None,
                (&["a"], &[], false),
                7
            )
            .err(),
            Some(SPLIT_SECTION)
        );
        let long = "x".repeat(70);
        let made = make(
            "r",
            "t",
            &info(json!(null), json!(long)),
            None,
            (&["a"], &[], false),
            7,
        )
        .unwrap();
        assert_eq!(made.room["section"], "x".repeat(60));
    }
}
