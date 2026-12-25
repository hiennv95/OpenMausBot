//! What a bot does with rooms from its own turn: a Chief makes and changes them, and any member posts into one (pinned
//! Node server/index.ts `create-room`, `manage-room` and `post-to-room`, `host/room-new-thread.ts`).
use super::handoff::{Root, bot_of, name_of, sender_of};
use super::threads::{Reply, Work, now, refused};
use super::{held, text};
use crate::workspace::claude_dispatch::publish_row;
use crate::workspace::projection::append_snapshot;
use crate::workspace::room_writes::records::{
    Refusal, Roster as Stored, decider_routes, edit_room, make_room, open_thread,
};
use crate::workspace::turn_target::TurnTarget;
use crate::workspace::writable::task_fork::title_from_message;
use crate::workspace::{harness_history, line_language};
use omb_backend::harness_mcp::{ESCALATE_WINDOW, RoomPostAttempt, is_chief, mention_refusal};
use omb_backend::js_data::trim;
use omb_backend::skills::manage::server_line;
use omb_backend::template_privacy::redact_credentials;
use rusqlite::OptionalExtension;
use serde_json::{Map, Value, json};
use std::io;

const ROOMS_PER_TURN: u32 = 4;
const POSTS_PER_TURN: u32 = 3;
const POST_MAX: usize = 4_000;
const NAME_MAX: usize = 100;
const TITLE_MAX: usize = 80;
const MEMBERS_MAX: usize = 100;
const BULLETIN_MAX: usize = 12_000;
const BUDGETS_MAX: usize = 1_000;
const NEW_TASK: &str = "New task";
const ENDED: &str = "This turn has ended, so nothing was changed.";

/// What one turn did with rooms.
#[derive(Default)]
pub(super) struct Counts {
    made: u32,
    opened: u32,
    posted: u32,
}

fn js_length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `sectionKey`.
fn section(record: &Value) -> &str {
    trim(record["section"].as_str().unwrap_or(""))
}

/// The fields of a body that takes only `known` ones, the caller's own two aside.
fn strict<'a>(body: &'a Value, known: &[&str]) -> Option<&'a Map<String, Value>> {
    body.as_object().filter(|fields| {
        fields.iter().all(|(key, value)| {
            known.contains(&key.as_str())
                || (matches!(key.as_str(), "fromBotId" | "fromThreadId") && value.is_string())
        })
    })
}

/// A text the body may leave out, no longer than `max`.
fn bounded(
    fields: &Map<String, Value>,
    key: &str,
    max: usize,
    trimmed: bool,
) -> Result<Option<String>, ()> {
    let Some(value) = fields.get(key) else {
        return Ok(None);
    };
    let text = value.as_str().ok_or(())?;
    let text = if trimmed { trim(text) } else { text };
    if js_length(text) > max || (trimmed && text.is_empty()) {
        return Err(());
    }
    Ok(Some(text.to_owned()))
}

fn member_ids(fields: &Map<String, Value>) -> Result<Option<Vec<String>>, ()> {
    let Some(value) = fields.get("memberIds") else {
        return Ok(None);
    };
    let ids = value
        .as_array()
        .filter(|ids| (1..=MEMBERS_MAX).contains(&ids.len()))
        .ok_or(())?;
    ids.iter()
        .map(|id| id.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()
        .map(Some)
        .ok_or(())
}

struct NewRoom {
    name: String,
    members: Vec<String>,
    bulletin: String,
}

fn new_room(body: &Value) -> Result<NewRoom, ()> {
    let fields = strict(body, &["name", "memberIds", "section", "bulletin"]).ok_or(())?;
    Ok(NewRoom {
        name: bounded(fields, "name", NAME_MAX, true)?.ok_or(())?,
        members: member_ids(fields)?.ok_or(())?,
        bulletin: bounded(fields, "bulletin", BULLETIN_MAX, false)?.unwrap_or_default(),
    })
}

#[derive(Debug, PartialEq, Eq)]
struct Change {
    room: String,
    action: String,
    members: Option<Vec<String>>,
    name: Option<String>,
    bulletin: Option<String>,
}

fn change_of(body: &Value) -> Result<Change, ()> {
    const ACTIONS: [&str; 6] = [
        "add_members",
        "remove_members",
        "set_members",
        "rename",
        "set_bulletin",
        "new_thread",
    ];
    let fields = strict(body, &["roomId", "action", "memberIds", "name", "bulletin"]).ok_or(())?;
    let text = |key: &str| fields.get(key).and_then(Value::as_str).ok_or(());
    Ok(Change {
        room: text("roomId")?.to_owned(),
        action: text("action").and_then(|action| {
            ACTIONS
                .contains(&action)
                .then(|| action.to_owned())
                .ok_or(())
        })?,
        members: member_ids(fields)?,
        name: bounded(fields, "name", NAME_MAX, true)?,
        bulletin: bounded(fields, "bulletin", BULLETIN_MAX, false)?,
    })
}

/// The members a room has after a change; `None` when the change may not make them.
fn next_members(
    action: &str,
    now: &[String],
    named: &[String],
    may: &dyn Fn(&String) -> bool,
    chief: &str,
) -> Option<Vec<String>> {
    let next: Vec<String> = match action {
        "add_members" => {
            let mut next = now.to_vec();
            for id in named {
                if !next.contains(id) {
                    next.push(id.clone());
                }
            }
            next
        }
        "remove_members" => now
            .iter()
            .filter(|id| !named.contains(id))
            .cloned()
            .collect(),
        _ => named.to_vec(),
    };
    (next.iter().any(|id| id == chief) && next.iter().all(may)).then_some(next)
}

fn told((status, body): Refusal) -> Reply {
    (status.as_u16(), body)
}

fn listed(record: &Value) -> Vec<String> {
    record["memberIds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// A Chief and the bots it may gather: itself and the ones it reaches.
struct Gatherer {
    id: String,
    section: String,
    allowed: Vec<String>,
}

impl Gatherer {
    fn may(&self, id: &String) -> bool {
        self.allowed.contains(id)
    }

    fn roster(&self, ids: &[String]) -> bool {
        ids.contains(&self.id) && ids.iter().all(|id| self.may(id))
    }
}

impl Work<'_> {
    fn count<T>(&self, act: impl FnOnce(&mut Root) -> T) -> Option<T> {
        held(&self.this.roots)
            .get_mut(self.here())
            .filter(|root| root.generation == self.calling.generation)
            .map(act)
    }

    fn gatherer(&self, body: &Value) -> Result<Gatherer, Reply> {
        let (roster, mut allowed) = self.roster()?;
        let chief = roster
            .bots
            .iter()
            .find(|bot| bot["id"] == self.from())
            .filter(|bot| bot["hidden"] != true && is_chief(&roster, self.from()));
        let Some(chief) = chief else {
            return Err(refused(
                403,
                "only an active section Chief of Staff can manage rooms",
            ));
        };
        if !body.is_object() {
            return Err(refused(400, "room request must be a JSON object"));
        }
        let own = section(chief);
        if body
            .get("section")
            .is_some_and(|section| section.as_str().map(trim) != Some(own))
        {
            return Err(refused(
                403,
                "rooms stay in your own department; ask the person to move them",
            ));
        }
        allowed.push(self.from().to_owned());
        Ok(Gatherer {
            id: self.from().to_owned(),
            section: own.to_owned(),
            allowed,
        })
    }

    pub(super) fn create_room(&self, body: &Value) -> io::Result<Reply> {
        let chief = match self.gatherer(body) {
            Ok(chief) => chief,
            Err(refusal) => return Ok(refusal),
        };
        match self.count(|root| root.rooms.made) {
            None => return Ok(refused(409, ENDED)),
            Some(ROOMS_PER_TURN..) => {
                return Ok(refused(429, "you can create at most 4 rooms in one turn"));
            }
            Some(_) => {}
        }
        let Ok(asked) = new_room(body) else {
            return Ok(refused(
                400,
                "provide a room name, memberIds, and optional bulletin (at most 12000 characters)",
            ));
        };
        let mut members = vec![chief.id.clone()];
        for id in asked.members {
            if !members.contains(&id) {
                members.push(id);
            }
        }
        if !chief.roster(&members) {
            return Ok(refused(
                403,
                "include yourself and only active bots you can reach (list_bots)",
            ));
        }
        let responder = if decider_routes(self.lease) {
            json!({"kind": "auto", "fallbackBotId": chief.id})
        } else {
            json!({"kind": "member", "botId": chief.id})
        };
        let request = json!({
            "name": redact_credentials(&asked.name, &[]), "memberIds": members,
            "section": chief.section,
            "setup": {
                "bulletin": redact_credentials(&asked.bulletin, &[]),
                "defaultResponder": responder,
            },
        });
        let made = Stored::read(self.lease)
            .and_then(|stored| make_room(&self.turns.writes, self.lease, &stored, &request));
        let room = match made {
            Ok(room) => room,
            Err(refusal) => return Ok(told(refusal)),
        };
        self.count(|root| root.rooms.made += 1);
        let members = listed(&room);
        let section = Some(section(&room))
            .filter(|name| !name.is_empty())
            .unwrap_or("General");
        Ok((
            201,
            json!({
                "id": room["id"], "name": room["name"], "section": section,
                "memberIds": members, "memberCount": members.len(),
            }),
        ))
    }

    pub(super) fn manage_room(&self, body: &Value) -> io::Result<Reply> {
        let chief = match self.gatherer(body) {
            Ok(chief) => chief,
            Err(refusal) => return Ok(refusal),
        };
        let Ok(change) = change_of(body) else {
            return Ok(refused(
                400,
                "provide roomId and a supported room action; section moves are user-only",
            ));
        };
        let stored = match Stored::read(self.lease) {
            Ok(stored) => stored,
            Err(refusal) => return Ok(told(refusal)),
        };
        let room = stored.room(&change.room).filter(|room| {
            room["dm"] != true && section(room) == chief.section && chief.roster(&listed(room))
        });
        let Some(room) = room else {
            return Ok(refused(
                403,
                "you can only manage rooms you belong to in your own department, whose members you can all reach; no bot needs adding to get work, since coordinate_bots reaches bots outside the room directly",
            ));
        };
        let patch = match change.action.as_str() {
            "new_thread" => return self.new_thread(room, change.name.as_deref()),
            "rename" => {
                let Some(name) = change.name else {
                    return Ok(refused(400, "rename requires a name"));
                };
                json!({"name": redact_credentials(&name, &[])})
            }
            "set_bulletin" => {
                let Some(bulletin) = change.bulletin else {
                    return Ok(refused(
                        400,
                        "set_bulletin requires bulletin text; use an empty string to clear it",
                    ));
                };
                json!({"bulletin": redact_credentials(&bulletin, &[])})
            }
            action => {
                let may = |id: &String| chief.may(id);
                let Some(named) = change.members.filter(|ids| ids.iter().all(may)) else {
                    return Ok(refused(
                        403,
                        "memberIds must name only yourself or active bots you can reach (list_bots)",
                    ));
                };
                let Some(next) = next_members(action, &listed(room), &named, &may, &chief.id)
                else {
                    return Ok(refused(
                        403,
                        "keep yourself in the room; only the user can remove its managing Chief",
                    ));
                };
                json!({"memberIds": next})
            }
        };
        let room = match edit_room(
            &self.turns.writes,
            self.lease,
            &stored,
            &change.room,
            &patch,
        ) {
            Ok(room) => room,
            Err(refusal) => return Ok(told(refusal)),
        };
        let members = listed(&room);
        Ok((
            200,
            json!({
                "ok": true, "memberIds": members, "memberCount": members.len(),
                "message": format!("Updated room “{}”.", text_of(&room, "name")),
            }),
        ))
    }

    /// `openRoomThread`.
    fn new_thread(&self, room: &Value, name: Option<&str>) -> io::Result<Reply> {
        match self.count(|root| root.rooms.opened) {
            None => return Ok(refused(409, ENDED)),
            Some(ROOMS_PER_TURN..) => {
                return Ok(refused(
                    429,
                    "you can open at most 4 room threads in one turn",
                ));
            }
            Some(_) => {}
        }
        if name.is_some_and(|name| {
            js_length(name) > TITLE_MAX
                || name.contains(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        }) {
            return Ok(refused(
                400,
                "a new_thread title must fit on one line, at most 80 characters",
            ));
        }
        let title = name.map_or_else(
            || NEW_TASK.to_owned(),
            |name| redact_credentials(name, &[]).to_string(),
        );
        let mut fields = Map::new();
        fields.insert("openedByBotId".into(), json!(self.from()));
        let task = open_thread(
            &self.turns.writes,
            self.lease,
            text_of(room, "id"),
            (&title, true),
            &fields,
        )?;
        self.count(|root| root.rooms.opened += 1);
        let (title, thread) = (text_of(&task, "title"), text_of(&task, "threadId"));
        Ok((
            201,
            json!({
                "ok": true, "threadId": thread, "title": title,
                "message": format!(
                    "Opened thread “{title}” [thread: {thread}] in room “{}”. It is now the room's current thread, so post_to_room for this room and coordinate_bots sent from outside this room go there; coordinate_bots from inside this room stays in that conversation.",
                    text_of(room, "name")
                ),
            }),
        ))
    }

    /// The last time a person wrote in the room, in its open conversation or one a post opened lately.
    fn last_human(&self, room: &Value, now: u64) -> io::Result<Option<u64>> {
        let sql = |error: rusqlite::Error| io::Error::other(error);
        let mut guard = self.reads.history.database()?;
        let Some(db) = guard.as_mut() else {
            return Ok(None);
        };
        let active = text_of(room, "threadId");
        let mut threads = vec![active];
        threads.extend(
            room["tasks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|task| {
                    let changed = task["updatedAt"]
                        .as_u64()
                        .or_else(|| task["createdAt"].as_u64())
                        .unwrap_or(0);
                    now.saturating_sub(changed) < ESCALATE_WINDOW
                })
                .map(|task| text_of(task, "threadId"))
                .filter(|thread| *thread != active),
        );
        let mut latest = None;
        for thread in threads {
            if thread != active {
                let opened_by_post: Option<bool> = db
                    .query_row(
                        "SELECT json_extract(json, '$.peerPost') IS NOT NULL FROM messages WHERE thread_id = ?1 ORDER BY rowid LIMIT 1",
                        [thread],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(sql)?;
                if opened_by_post != Some(true) {
                    continue;
                }
            }
            let at: Option<u64> = db
                .query_row(
                    "SELECT max(at) FROM messages WHERE thread_id = ?1 AND role = 'user' AND kind = 'text' AND json_extract(json, '$.via') IS NULL",
                    [thread],
                    |row| row.get(0),
                )
                .map_err(sql)?;
            latest = latest.max(at);
        }
        Ok(latest)
    }

    pub(super) fn post_to_room(&self, body: &Value) -> io::Result<Reply> {
        let voice = match &body["attachVoiceNote"] {
            Value::Null => false,
            Value::Bool(voice) => *voice,
            _ => return Ok(refused(400, "attachVoiceNote must be true or false")),
        };
        let group = trim(text_of(body, "groupId"));
        let message = trim(text_of(body, "message"));
        if group.is_empty() || message.is_empty() {
            return Ok(refused(
                400,
                "post_to_room needs group_id (from list_rooms) and message",
            ));
        }
        let turn = self.count(|root| {
            (
                root.rooms.posted,
                (!root.coordinated).then_some(root.started),
                root.node.clone(),
            )
        });
        let Some((posted, asked_at, node)) = turn else {
            return Ok(refused(409, ENDED));
        };
        if posted >= POSTS_PER_TURN {
            return Ok(refused(
                429,
                format!(
                    "You have already posted {POSTS_PER_TURN} times this turn, which is the limit. Do not retry — finish your turn and say anything further to the user directly."
                ),
            ));
        }
        if js_length(message) > POST_MAX {
            return Ok(refused(
                400,
                format!(
                    "a room post is at most {POST_MAX} characters — post the short version and keep the detail in your own reply"
                ),
            ));
        }
        let stored = match Stored::read(self.lease) {
            Ok(stored) => stored,
            Err(refusal) => return Ok(told(refusal)),
        };
        let Some(room) = stored.room(group) else {
            return Ok(refused(
                404,
                "no such room — call list_rooms and copy the exact id from the result",
            ));
        };
        if let Some(refusal) = self.may_speak(room)? {
            return Ok(refusal);
        }
        let members: Vec<&Value> = listed(room)
            .iter()
            .filter_map(|id| stored.bots.iter().find(|bot| bot["id"] == id.as_str()))
            .collect();
        if let Some((status, words)) = mention_refusal(
            &body["mentionIds"],
            message,
            text_of(room, "name"),
            &members,
        ) {
            return Ok(refused(status, words));
        }
        let Some(poster) = bot_of(self.reads, self.from()) else {
            return Ok(refused(404, "your bot is gone"));
        };
        let at = now();
        // A person's own ask counts as someone minding the room; a turn an automation or a teammate began does not.
        let unattended = self.unattended(&node)?;
        let asked_at = asked_at.filter(|_| !unattended);
        let attempt = RoomPostAttempt {
            bot: self.from(),
            bot_name: name_of(&poster),
            text: message,
            now: at,
            last_human: self.last_human(room, at)?.max(asked_at),
        };
        if let Err(words) = self.admit(group, &attempt) {
            return Ok(refused(429, words));
        }
        if voice {
            return Ok(refused(
                400,
                "no voice note to attach — call send_voice_note in this turn first",
            ));
        }
        let peer_post = if unattended {
            json!({"unattended": true})
        } else {
            json!({})
        };
        let row = self.say_in_room(room, &poster, message, peer_post)?;
        self.count(|root| root.rooms.posted += 1);
        self.say_posted(room, text_of(&row.0, "threadId"), &poster)?;
        Ok((
            201,
            json!({
                "ok": true, "messageId": row.1["id"], "roomName": room["name"],
                "attachedVoiceNote": false,
            }),
        ))
    }

    /// `roomPostEligibility`.
    fn may_speak(&self, room: &Value) -> io::Result<Option<Reply>> {
        if room["dm"] == true {
            return Ok(Some(refused(
                400,
                "that is a one-to-one bot channel, not a room — use coordinate_bots to reach a single bot",
            )));
        }
        if !listed(room).iter().any(|id| id == self.from()) {
            return Ok(Some(refused(403, "you are not a member of that room")));
        }
        let guard = self.reads.history.database()?;
        let pending = harness_history::setup_pending(room, guard.as_ref())
            .map_err(|_| io::Error::other("the room's setup could not be read"))?;
        Ok(pending.then(|| {
            refused(
                409,
                "that room is still being set up — it cannot receive messages yet",
            )
        }))
    }

    /// Whether the turn's work began without a person, and whether its own conversation is an automation's.
    fn unattended(&self, node: &str) -> io::Result<bool> {
        let run = bot_of(self.reads, self.from()).is_some_and(|bot| {
            bot["tasks"].as_array().is_some_and(|tasks| {
                tasks.iter().any(|task| {
                    task["threadId"] == self.here()
                        && task["routineRunId"]
                            .as_str()
                            .is_some_and(|id| !id.is_empty())
                })
            })
        });
        if run {
            return Ok(true);
        }
        self.this
            .with_runtime(self.reads, self.lease, &self.turns.dispatch, |runtime| {
                let row = runtime.store().get(node)?;
                let root = match row.as_ref().map(|row| text(row, "rootId").to_owned()) {
                    Some(id) if !id.is_empty() && id != node => runtime.store().get(&id)?,
                    _ => row,
                };
                Ok(root
                    .as_ref()
                    .is_none_or(omb_backend::runtime_record::unattended))
            })
    }

    fn admit(&self, room: &str, attempt: &RoomPostAttempt) -> Result<(), String> {
        let mut budgets = held(&self.this.room_posts);
        let mut budget = budgets
            .iter()
            .position(|(id, _)| id == room)
            .map(|at| budgets.remove(at).1)
            .unwrap_or_default();
        let admitted = budget.admit(attempt);
        if budgets.len() >= BUDGETS_MAX {
            budgets.remove(0);
        }
        budgets.push((room.to_owned(), budget));
        admitted
    }

    /// The post in a conversation of its own in the room (`roomPostThread`), with that conversation and the row.
    fn say_in_room(
        &self,
        room: &Value,
        poster: &Value,
        message: &str,
        peer_post: Value,
    ) -> io::Result<(Value, Value)> {
        let words = redact_credentials(message, &[]).to_string();
        let title = title_from_message(&words);
        let mut fields = Map::new();
        fields.insert("unread".into(), json!(true));
        if title != NEW_TASK {
            fields.insert("titleFromFirstMessage".into(), json!(true));
            fields.insert("titleMode".into(), json!("automatic"));
        }
        let active = &room["threadId"];
        let archived = room["tasks"].as_array().is_some_and(|tasks| {
            tasks
                .iter()
                .any(|task| task["threadId"] == *active && !task["archivedAt"].is_null())
        });
        let id = text_of(room, "id");
        let task = open_thread(
            &self.turns.writes,
            self.lease,
            id,
            (&title, archived),
            &fields,
        )?;
        let thread = text_of(&task, "threadId").to_owned();
        let row = self.turns.writes.writable.messages.append_activity(
            self.lease,
            &thread,
            json!({
                "kind": "text", "text": words, "from": sender_of(poster), "peerPost": peer_post,
            }),
        )?;
        let workspace = &self.reads.app.workspace;
        let mut state = workspace.state.lock().expect("workspace lock");
        if let Some(held) = state.snapshot["groups"]
            .as_array_mut()
            .expect("projected groups")
            .iter_mut()
            .find(|held| held["id"] == id && held["threadId"] == thread.as_str())
        {
            append_snapshot(held, &row);
        }
        workspace.publish_frame(
            &mut state,
            "message",
            json!({ "threadId": thread, "message": row }),
        );
        Ok((task, row))
    }

    /// The line in the bot's own conversation that says where it posted.
    fn say_posted(&self, room: &Value, posted_in: &str, poster: &Value) -> io::Result<()> {
        let language = line_language::of(self.lease.directory());
        let words = server_line(language.as_deref(), "server.rooms.postedIn")
            .replace("{room}", text_of(room, "name"));
        let row = self.turns.writes.writable.messages.append_activity(
            self.lease,
            self.here(),
            json!({
                "kind": "activity", "tool": {"name": words, "ok": true},
                "comm": {
                    "groupId": room["id"], "threadId": posted_in, "withBotId": poster["id"],
                    "withName": room["name"], "withColor": poster["color"],
                },
            }),
        )?;
        let target = TurnTarget {
            bot_id: self.from().to_owned(),
            thread: self.here().to_owned(),
        };
        let mut state = self
            .reads
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock");
        publish_row(
            &self.turns.writes,
            &target,
            &mut state,
            "message",
            &row,
            &row,
        );
        Ok(())
    }
}

fn text_of<'a>(record: &'a Value, key: &str) -> &'a str {
    record[key].as_str().unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_room_request_takes_only_its_own_fields() {
        let fine = json!({
            "fromBotId": "a", "fromThreadId": "t", "name": " Ops ", "memberIds": ["b"],
            "bulletin": "  kept  ",
        });
        let room = new_room(&fine).ok().expect("a room");
        assert_eq!(
            (room.name.as_str(), room.bulletin.as_str()),
            ("Ops", "  kept  ")
        );
        for (key, value) in [
            ("name", json!(" ")),
            ("name", json!("x".repeat(101))),
            ("name", json!(1)),
            ("memberIds", json!([])),
            ("memberIds", json!(["a", 1])),
            ("memberIds", json!(vec!["a"; 101])),
            ("bulletin", json!("x".repeat(12_001))),
            ("bulletin", Value::Null),
            ("fromBotId", json!(1)),
            ("cwd", json!("/")),
        ] {
            let mut body = fine.clone();
            body[key] = value;
            assert!(new_room(&body).is_err(), "{key}");
        }
    }

    #[test]
    fn a_change_names_a_known_action() {
        let change = change_of(&json!({"roomId": "r", "action": "rename", "name": "N"})).unwrap();
        assert_eq!(change.name.as_deref(), Some("N"));
        for refused in [
            json!({"roomId": "r", "action": "delete"}),
            json!({"roomId": "r", "action": "create"}),
            json!({"action": "rename"}),
            json!({"roomId": "r", "action": "rename", "section": "Ops"}),
            json!([]),
        ] {
            assert!(change_of(&refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn a_chief_keeps_itself_in_and_gathers_only_bots_it_reaches() {
        let ids = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        let may = |id: &String| ["chief", "a", "b"].contains(&id.as_str());
        let next = |action: &str, now: &[&str], named: &[&str]| {
            next_members(action, &ids(now), &ids(named), &may, "chief")
        };
        assert_eq!(
            next("add_members", &["chief", "a"], &["a", "b"]),
            Some(ids(&["chief", "a", "b"]))
        );
        assert_eq!(
            next("remove_members", &["chief", "a"], &["a"]),
            Some(ids(&["chief"]))
        );
        assert_eq!(next("remove_members", &["chief", "a"], &["chief"]), None);
        assert_eq!(next("set_members", &["chief"], &["a"]), None);
        assert_eq!(next("set_members", &["chief"], &["chief", "far"]), None);
    }
}
