//! Rooms made, ordered, changed and deleted by the person (pinned Node's `routes/groups.ts`, `routes/group-order.ts`,
//! `default-groups.ts` and the room parts of `routes/channels.ts`), on a server with no other people's accounts.
//!
//! A bot that is not open to everyone needs the audience rules of a team, which this backend does not keep: a room with
//! one is refused with 501 and nothing is written.

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use omb_backend::cloud_send::audience::{Visibility, stored as stored_visibility};
use omb_backend::cloud_send::made::{Made, RoomInfo, make};
use omb_backend::js_data::trim;
use omb_backend::registry::{Part, RoomTaskSave, create_room_task, read_leased_part};
use omb_backend::routines::js_to_string;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::io;

use super::{answer, body_json, checked_responder, js_length, now_ms, refuse, set};
use crate::workspace::DEFAULT_PAGE;
use crate::workspace::department_file;
use crate::workspace::projection::{self, room_chief_absent};
use crate::workspace::snapshot_cache::{Snapshot, limit_messages};
use crate::workspace::writable::cloud_merge::add_room;
use crate::workspace::writable::task_create::checked_cwd;
use crate::workspace::writable::{ConversationWrites, Gate as Lease, settings};

const NAME_MAX: usize = 100;
const SECTION_MAX: usize = 60;
const BULLETIN_MAX: usize = 12_000;
const DESCRIPTION_MAX: usize = 120;
const MAX_TURNS_PER_MEMBER: u64 = 5;
const MAX_TURN_MINUTES: u64 = 1_440;
const NAMED: usize = 3;
const RESTRICTED: &str = "a room with a bot that is not open to everyone is not ported to the Rust backend, so nothing was changed";
const ROUTINES: &str = "deleting a room that a routine or a scheduled message uses is not ported to the Rust backend, so nothing was changed";
const NARROWED: &str = "a team room an older server narrowed is not ported to the Rust backend, so nothing was changed";
const PAIRED_FIELDS: [&str; 10] = [
    "name",
    "bulletin",
    "unread",
    "pinnedMessageId",
    "section",
    "turnTimeoutMinutes",
    "memberIds",
    "defaultResponder",
    "turnsPerMember",
    "cwd",
];

/// The status and body of a call that changed nothing.
pub(in crate::workspace) type Refusal = (StatusCode, Value);

fn no(status: StatusCode, message: impl AsRef<str>) -> Refusal {
    (status, json!({ "error": message.as_ref() }))
}

fn bad(message: impl AsRef<str>) -> Refusal {
    no(StatusCode::BAD_REQUEST, message)
}

fn unsaved(cause: &io::Error) -> Refusal {
    eprintln!("could not save the room: {cause}");
    no(StatusCode::INTERNAL_SERVER_ERROR, "could not save the room")
}

fn no_route(method: &Method, path: &str) -> Response {
    refuse(StatusCode::NOT_FOUND, &format!("no route: {method} {path}"))
}

fn text<'a>(record: &'a Value, key: &str) -> &'a str {
    record[key].as_str().unwrap_or("")
}

fn truthy(value: &Value) -> bool {
    !matches!(value, Value::Null | Value::Bool(false))
}

fn section_key(record: &Value) -> &str {
    trim(text(record, "section"))
}

/// The bots and rooms as the folder holds them, read under the lease that the write is made with.
pub(in crate::workspace) struct Roster {
    pub(in crate::workspace) bots: Vec<Value>,
    pub(in crate::workspace) rooms: Vec<Value>,
}

impl Roster {
    pub(in crate::workspace) fn read(lease: &WorkspaceLease) -> Result<Self, Refusal> {
        let part = |part| match read_leased_part(lease, part) {
            Ok(Value::Array(records)) => Ok(records),
            _ => Err(no(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the rooms could not be read",
            )),
        };
        Ok(Self {
            bots: part(Part::Bots)?,
            rooms: part(Part::Rooms)?,
        })
    }

    fn bot(&self, id: &str) -> Option<&Value> {
        self.bots.iter().find(|bot| bot["id"] == id)
    }

    pub(in crate::workspace) fn room(&self, id: &str) -> Option<&Value> {
        self.rooms.iter().find(|room| room["id"] == id)
    }

    /// `eligibleTeamBots`.
    fn team(&self) -> impl Iterator<Item = &Value> {
        self.bots
            .iter()
            .filter(|bot| !truthy(&bot["hidden"]) && !truthy(&bot["defaultBot"]))
    }

    fn all_open(&self, ids: &[String]) -> bool {
        ids.iter()
            .filter_map(|id| self.bot(id))
            .all(open_to_everyone)
    }

    /// `checkedMemberIds`.
    fn members(&self, value: &Value) -> Result<Vec<String>, String> {
        let Some(asked) = value.as_array() else {
            return Err("memberIds must be a list of bot IDs".to_owned());
        };
        let known = |id: &Value| {
            id.as_str().is_some_and(|id| {
                !trim(id).is_empty() && (self.bot(id).is_some() || id.starts_with("link-"))
            })
        };
        if let Some(unknown) = asked.iter().find(|id| !known(id)) {
            return Err(format!("unknown channel member: {}", js_to_string(unknown)));
        }
        let mut members: Vec<String> = Vec::new();
        for id in asked.iter().filter_map(Value::as_str) {
            if self.bot(id).is_some() && !members.iter().any(|known| known == id) {
                members.push(id.to_owned());
            }
        }
        if members.is_empty() {
            return Err("a channel needs at least one bot".to_owned());
        }
        if members
            .iter()
            .filter_map(|id| self.bot(id))
            .all(|bot| truthy(&bot["hidden"]))
        {
            return Err(
                "a channel needs at least one active bot — every member given is archived"
                    .to_owned(),
            );
        }
        Ok(members)
    }

    /// `uniqueRoomName`.
    fn unique_name(&self, preferred: &str) -> String {
        let folded = |name: &str| trim(name).to_lowercase();
        let taken: HashSet<String> = self
            .rooms
            .iter()
            .filter(|room| !truthy(&room["dm"]))
            .map(|room| folded(text(room, "name")))
            .collect();
        std::iter::once(preferred.to_owned())
            .chain(std::iter::once(format!("{preferred} Group")))
            .chain((2..).map(|n| format!("{preferred} {n}")))
            .find(|name| !taken.contains(&folded(name)))
            .expect("an endless list of names")
    }
}

fn open_to_everyone(bot: &Value) -> bool {
    matches!(
        stored_visibility(bot.get("visibility").unwrap_or(&Value::Null)),
        Visibility::Everyone
    )
}

fn fits_on_one_line(text: &str) -> bool {
    !text.contains(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

fn name_refusal(name: &str, what: &str) -> Option<Refusal> {
    if js_length(name) > NAME_MAX {
        return Some(bad(format!("{what} name must be at most 100 characters")));
    }
    (!fits_on_one_line(name)).then(|| {
        (
            StatusCode::BAD_REQUEST,
            json!({
                "error": "room name must fit on one line",
                "errorKey": "serverError.room.nameOneLine",
            }),
        )
    })
}

/// `newRoomName`: a room's name from its bots, numbered when another room already has it.
fn new_room_name(bots: &[&str], taken: &[&str]) -> String {
    let names: Vec<String> = bots
        .iter()
        .map(|name| omb_backend::harness_mcp::folded_title(name))
        .filter(|name| !name.is_empty())
        .collect();
    let shown = &names[..names.len().min(NAMED)];
    let rest = names.len() - shown.len();
    let mut base = if rest > 0 {
        format!("{} +{rest}", shown.join(", "))
    } else {
        match shown {
            [] => String::new(),
            [one] => one.clone(),
            [first @ .., last] => format!("{} & {last}", first.join(", ")),
        }
    };
    let mut count = shown.len();
    while js_length(&base) > NAME_MAX - 4 && count > 1 {
        base = format!(
            "{} +{}",
            names[..count - 1].join(", "),
            names.len() - count + 1
        );
        count -= 1;
    }
    let base = trim(&cut(&base, NAME_MAX - 4)).to_owned();
    std::iter::once(base.clone())
        .chain((2..).map(|n| format!("{base} {n}")))
        .find(|name| !taken.contains(&name.as_str()))
        .expect("an endless list of names")
}

/// `text.slice(0, max)`, short of a character JavaScript would cut in two.
fn cut(text: &str, max: usize) -> String {
    let mut units = 0;
    text.chars()
        .take_while(|character| {
            units += character.len_utf16();
            units <= max
        })
        .collect()
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// `deciderReady(cfg, "roomRouting")`.
pub(in crate::workspace) fn decider_routes(lease: &WorkspaceLease) -> bool {
    let config: Value = std::fs::read(lease.directory().join("config.json"))
        .ok()
        .and_then(|bytes| omb_backend::json_input::from_slice(&bytes).ok())
        .unwrap_or(Value::Null);
    omb_backend::settings_status::decides_rooms(&config, env)
}

/// `newRoomResponder`.
fn new_room_responder(lease: &WorkspaceLease, members: &[String]) -> Value {
    match members {
        [] => json!({"kind": "mentions"}),
        [first, _, ..] if decider_routes(lease) => {
            json!({"kind": "auto", "fallbackBotId": first})
        }
        [first, ..] => json!({"kind": "member", "botId": first}),
    }
}

/// `defaultResponderFor`.
fn led_by_chief(bots: &[&Value]) -> Value {
    bots.iter()
        .find(|bot| truthy(&bot["chiefOfStaff"]))
        .map_or_else(
            || json!({"kind": "auto"}),
            |chief| json!({"kind": "member", "botId": chief["id"]}),
        )
}

struct Draft {
    name: String,
    members: Vec<String>,
    responder: Value,
    bulletin: String,
    section: Option<String>,
    default_kind: Option<&'static str>,
    cross_department: bool,
}

/// `store.createGroup` for a finished room; the room as the apps show it.
fn create(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    roster: &Roster,
    draft: Draft,
    again: bool,
) -> Result<Value, Refusal> {
    let known = department_file::read(lease.directory()).sections();
    let ids: Vec<&str> = roster
        .bots
        .iter()
        .filter_map(|bot| bot["id"].as_str())
        .collect();
    let chief = roster.bots.iter().any(|bot| truthy(&bot["chiefOfStaff"]));
    let id = uuid::Uuid::new_v4().to_string();
    let thread = uuid::Uuid::new_v4().to_string();
    let info = RoomInfo {
        name: draft.name,
        bulletin: draft.bulletin,
        members: draft.members,
        responder: Some(draft.responder),
        section: draft.section.map(Value::String),
        set_up: true,
        floor: None,
    };
    let mut made: Made = make(&id, &thread, &info, None, (&ids, &known, chief), now_ms())
        .map_err(|why| no(StatusCode::NOT_IMPLEMENTED, why))?;
    let mut room = Map::new();
    for (key, value) in std::mem::take(&mut made.room) {
        if key == "setupCompletedAt" {
            if let Some(kind) = draft.default_kind {
                room.insert("defaultKind".into(), json!(kind));
            }
            if draft.cross_department {
                room.insert("crossDepartment".into(), json!(true));
            }
        }
        room.insert(key, value);
    }
    made.room = room;
    let department = match made.department.as_deref() {
        Some(name) => department_file::register(lease.directory(), name)
            .map_err(|cause| unsaved(&cause))?
            .then_some(name),
        None => None,
    };
    add_room(
        &writes.app.workspace,
        &writes.cloud(),
        lease,
        &made,
        department,
        again,
    )
    .map_err(|cause| unsaved(&cause))
}

fn made_reply(room: &Value) -> Response {
    let mut group = settings(room);
    group["messages"] = json!([]);
    answer(StatusCode::CREATED, json!({ "group": group }))
}

async fn under_lease(
    writes: ConversationWrites,
    act: impl FnOnce(&ConversationWrites, &WorkspaceLease) -> Result<Response, Refusal> + Send + 'static,
) -> Response {
    let Some(slot) = writes.slot() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        writes
            .with_lease(Lease::Write, |lease| {
                act(&writes, lease).unwrap_or_else(|(status, body)| answer(status, body))
            })
            .unwrap_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())
    })
    .await
    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub(super) async fn rooms(
    State(writes): State<ConversationWrites>,
    method: Method,
    body: Body,
) -> Response {
    if method != Method::POST {
        return no_route(&method, "/api/groups");
    }
    let body = match body_json(body).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    under_lease(writes, move |writes, lease| {
        let roster = Roster::read(lease)?;
        make_room(writes, lease, &roster, &body).map(|room| made_reply(&room))
    })
    .await
}

/// `createChannel`: checks a new room and makes it.
pub(in crate::workspace) fn make_room(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    roster: &Roster,
    body: &Value,
) -> Result<Value, Refusal> {
    let draft = draft_of(lease, roster, body)?;
    create(writes, lease, roster, draft, false)
}

/// `updateChannel`: checks a change to a room and saves it.
pub(in crate::workspace) fn edit_room(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    roster: &Roster,
    id: &str,
    body: &Value,
) -> Result<Value, Refusal> {
    let patch = patch_of(writes, lease, roster, id, body)?;
    change(writes, lease, roster, id, &patch, false)
}

fn draft_of(lease: &WorkspaceLease, roster: &Roster, body: &Value) -> Result<Draft, Refusal> {
    let Some(fields) = body.as_object() else {
        return Err(bad("channel must be a JSON object"));
    };
    if body["peopleOnly"] == true {
        return Err(bad("A people-only group needs a team, a name and no bots."));
    }
    let members = roster.members(&body["memberIds"]).map_err(bad)?;
    if !roster.all_open(&members) {
        return Err(no(StatusCode::NOT_IMPLEMENTED, RESTRICTED));
    }
    let name = match fields.get("name") {
        None => "",
        Some(Value::String(name)) => trim(name),
        Some(_) => return Err(bad("channel name must be a string")),
    };
    let name = if name.is_empty() {
        let bots: Vec<&str> = members
            .iter()
            .filter_map(|id| roster.bot(id))
            .map(|bot| text(bot, "name"))
            .collect();
        let taken: Vec<&str> = roster.rooms.iter().map(|room| text(room, "name")).collect();
        new_room_name(&bots, &taken)
    } else {
        name.to_owned()
    };
    if let Some(refusal) = name_refusal(&name, "channel") {
        return Err(refusal);
    }
    let section = match &body["section"] {
        Value::Null => None,
        Value::String(section) => Some(trim(section).to_owned()).filter(|name| !name.is_empty()),
        _ => return Err(bad("context must be a string")),
    };
    if section
        .as_deref()
        .is_some_and(|section| js_length(section) > SECTION_MAX)
    {
        return Err(bad("context must be at most 60 characters"));
    }
    let (bulletin, responder) = match fields.get("setup") {
        None => (String::new(), new_room_responder(lease, &members)),
        Some(Value::Object(setup)) => {
            let Some(bulletin) = setup.get("bulletin").and_then(Value::as_str) else {
                return Err(bad("setup.bulletin must be a string"));
            };
            if js_length(bulletin) > BULLETIN_MAX {
                return Err(bad("setup.bulletin must be at most 12000 characters"));
            }
            let ids: Vec<&str> = members.iter().map(String::as_str).collect();
            let Some(responder) =
                checked_responder(setup.get("defaultResponder").unwrap_or(&Value::Null), &ids)
            else {
                return Err(bad("invalid setup.defaultResponder"));
            };
            (bulletin.to_owned(), responder)
        }
        Some(_) => return Err(bad("setup must be an object")),
    };
    Ok(Draft {
        name,
        members,
        responder,
        bulletin,
        section,
        default_kind: None,
        cross_department: false,
    })
}

pub(super) async fn cross_department(
    State(writes): State<ConversationWrites>,
    headers: HeaderMap,
    method: Method,
    body: Body,
) -> Response {
    if method != Method::POST {
        return one_room(writes, "cross-department".to_owned(), headers, method, body).await;
    }
    let body = match body_json(body).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    under_lease(writes, move |writes, lease| {
        let roster = Roster::read(lease)?;
        let draft = cross_draft(&roster, &body)?;
        create(writes, lease, &roster, draft, true).map(|room| made_reply(&room))
    })
    .await
}

/// `createCrossDepartmentGroup`.
fn cross_draft(roster: &Roster, body: &Value) -> Result<Draft, Refusal> {
    let texts = |key: &str| {
        body[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
    };
    let mut sections: Vec<&str> = Vec::new();
    for name in texts("sections").map(trim) {
        if !name.is_empty() && !sections.contains(&name) {
            sections.push(name);
        }
    }
    if sections.len() < 2 {
        return Err(bad("Pick at least two departments to coordinate"));
    }
    let picked: Vec<&str> = texts("botIds").collect();
    let requested: Vec<&Value> = roster
        .team()
        .filter(|bot| {
            if picked.is_empty() {
                sections.contains(&section_key(bot))
            } else {
                picked.contains(&text(bot, "id"))
            }
        })
        .collect();
    if requested.len() < 2 {
        return Err(bad(
            "Select at least two bots across the chosen departments",
        ));
    }
    if !requested.iter().all(|bot| open_to_everyone(bot)) {
        return Err(no(StatusCode::NOT_IMPLEMENTED, RESTRICTED));
    }
    let given = |key: &str| {
        body[key]
            .as_str()
            .map(trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    let name = given("name").unwrap_or_else(|| sections.join(" ↔ "));
    Ok(Draft {
        name: roster.unique_name(&name),
        members: requested
            .iter()
            .map(|bot| text(bot, "id").to_owned())
            .collect(),
        responder: led_by_chief(&requested),
        bulletin: given("bulletin").unwrap_or_else(|| {
            format!(
                "Inter-department coordination between {}.",
                sections.join(", ")
            )
        }),
        section: None,
        default_kind: None,
        cross_department: true,
    })
}

pub(super) async fn default_room(
    State(writes): State<ConversationWrites>,
    headers: HeaderMap,
    method: Method,
    body: Body,
) -> Response {
    if method != Method::POST {
        return one_room(writes, "default".to_owned(), headers, method, body).await;
    }
    let body = match body_json(body).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    under_lease(writes, move |writes, lease| {
        let roster = Roster::read(lease)?;
        let (room, created) = match body["kind"].as_str() {
            Some("team") => open_team_room(writes, lease, &roster)?,
            Some("department") => {
                let section = trim(body["section"].as_str().unwrap_or(""));
                if section.is_empty() {
                    return Err(bad("section is required for department default group"));
                }
                open_department_room(writes, lease, &roster, section)?
            }
            _ => return Err(bad("kind must be team or department")),
        };
        let mut group = settings(&room);
        let page = writes
            .history
            .full(text(&room, "threadId"))
            .map_err(|cause| unsaved(&cause))?;
        group["messages"] = Value::Array(page.messages);
        Ok(answer(
            if created {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            },
            json!({ "group": group, "created": created }),
        ))
    })
    .await
}

fn shown_room(writes: &ConversationWrites, id: &str) -> Option<Value> {
    let state = writes.app.workspace.state.lock().expect("workspace lock");
    state.snapshot["groups"]
        .as_array()?
        .iter()
        .find(|room| room["id"] == id)
        .cloned()
}

/// The room a default one already is, its members brought up to date.
fn kept_room(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    roster: &Roster,
    existing: &Value,
    patch: Option<Vec<(&'static str, Value)>>,
) -> Result<(Value, bool), Refusal> {
    let id = text(existing, "id");
    let room = match patch {
        Some(patch) => change(writes, lease, roster, id, &patch, true)?,
        None => shown_room(writes, id).ok_or_else(|| no(StatusCode::NOT_FOUND, "no such room"))?,
    };
    Ok((room, false))
}

/// `ensureDepartmentDefaultGroup`.
fn open_department_room(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    roster: &Roster,
    section: &str,
) -> Result<(Value, bool), Refusal> {
    let bots: Vec<&Value> = roster
        .team()
        .filter(|bot| section_key(bot) == section)
        .collect();
    let existing = roster.rooms.iter().find(|room| {
        !truthy(&room["dm"]) && room["defaultKind"] == "department" && section_key(room) == section
    });
    if bots.is_empty() {
        return match existing {
            Some(existing) => kept_room(writes, lease, roster, existing, None),
            None => Err(bad(format!(
                "Add at least one bot to {section} before opening its default group"
            ))),
        };
    }
    if !bots.iter().all(|bot| open_to_everyone(bot)) {
        return Err(no(StatusCode::NOT_IMPLEMENTED, RESTRICTED));
    }
    let members: Vec<String> = bots.iter().map(|bot| text(bot, "id").to_owned()).collect();
    if let Some(existing) = existing {
        let patch =
            (existing["memberIds"] != json!(members)).then(|| vec![("memberIds", json!(members))]);
        return kept_room(writes, lease, roster, existing, patch);
    }
    let draft = Draft {
        name: roster.unique_name(section),
        members,
        responder: led_by_chief(&bots),
        bulletin: format!(
            "Default team group for the {section} department. Start a new thread for each project, request, or discussion."
        ),
        section: Some(section.to_owned()),
        default_kind: Some("department"),
        cross_department: false,
    };
    create(writes, lease, roster, draft, true).map(|room| (room, true))
}

/// `teamWideBots`: every bot open to everyone, or past 8 each department's Chiefs, else its first two.
fn team_wide(roster: &Roster) -> Vec<&Value> {
    let open: Vec<&Value> = roster.team().filter(|bot| open_to_everyone(bot)).collect();
    if open.len() <= 8 {
        return open;
    }
    let mut sections: Vec<(&str, Vec<&Value>)> = Vec::new();
    for bot in open {
        let section = section_key(bot);
        match sections.iter_mut().find(|(name, _)| *name == section) {
            Some((_, bots)) => bots.push(bot),
            None => sections.push((section, vec![bot])),
        }
    }
    sections
        .into_iter()
        .flat_map(|(_, bots)| {
            let chiefs: Vec<&Value> = bots
                .iter()
                .filter(|bot| truthy(&bot["chiefOfStaff"]))
                .copied()
                .collect();
            if chiefs.is_empty() {
                bots.into_iter().take(2).collect()
            } else {
                chiefs
            }
        })
        .collect()
}

/// `ensureTeamDefaultGroup`.
fn open_team_room(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    roster: &Roster,
) -> Result<(Value, bool), Refusal> {
    let seated = team_wide(roster);
    let mut desired: Vec<String> = seated
        .iter()
        .map(|bot| text(bot, "id").to_owned())
        .collect();
    let existing = roster
        .rooms
        .iter()
        .find(|room| !truthy(&room["dm"]) && room["defaultKind"] == "team");
    let opened = if let Some(existing) = existing {
        let members: Vec<&str> = existing["memberIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let seats: Vec<&Value> = members.iter().filter_map(|id| roster.bot(id)).collect();
        if !matches!(&existing["audienceFloor"], Value::Null | Value::String(_))
            || existing["audienceFloor"]
                .as_str()
                .is_some_and(|floor| floor != "everyone")
            || (truthy(&existing["crossDepartment"])
                && !seats.is_empty()
                && !seats.iter().any(|bot| open_to_everyone(bot)))
        {
            return Err(no(StatusCode::NOT_IMPLEMENTED, NARROWED));
        }
        let stays = |id: &str| {
            roster
                .team()
                .any(|bot| bot["id"] == id && open_to_everyone(bot))
        };
        for id in members {
            if stays(id) && !desired.iter().any(|known| known == id) {
                desired.push(id.to_owned());
            }
        }
        let same = existing["memberIds"] == json!(desired) && !truthy(&existing["crossDepartment"]);
        let patch = (!same).then(|| {
            let lead = &existing["defaultResponder"];
            let gone = lead["kind"] == "member"
                && !desired
                    .iter()
                    .any(|id| lead["botId"].as_str() == Some(id.as_str()));
            let responder = if gone {
                let bots: Vec<&Value> = desired.iter().filter_map(|id| roster.bot(id)).collect();
                led_by_chief(&bots)
            } else {
                lead.clone()
            };
            vec![
                ("memberIds", json!(desired)),
                ("crossDepartment", json!(false)),
                ("defaultResponder", responder),
            ]
        });
        kept_room(writes, lease, roster, existing, patch)?
    } else {
        let draft = Draft {
            name: roster.unique_name("Everyone"),
            responder: if desired.is_empty() {
                json!({"kind": "mentions"})
            } else {
                led_by_chief(&seated)
            },
            members: desired,
            bulletin: "Default all-team coordination group. Use threads here to coordinate across departments and keep everyone aligned.".to_owned(),
            section: None,
            default_kind: Some("team"),
            cross_department: false,
        };
        (create(writes, lease, roster, draft, true)?, true)
    };
    mark_everyone(writes, lease, false).map_err(|cause| unsaved(&cause))?;
    Ok(opened)
}

/// `writeEveryoneRemoved`, and the apps told when that changed; whether it did.
fn mark_everyone(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    removed: bool,
) -> io::Result<bool> {
    if !department_file::set_everyone_removed(lease.directory(), removed)? {
        return Ok(false);
    }
    let workspace = &writes.app.workspace;
    let mut state = workspace.state.lock().expect("workspace lock");
    let meta = &mut state.snapshot["departmentMeta"];
    if let Some(meta) = meta.as_object_mut() {
        if removed {
            meta.insert("everyoneRemoved".into(), json!(true));
        } else {
            meta.shift_remove("everyoneRemoved");
        }
    }
    let meta = meta.clone();
    workspace.publish_frame(
        &mut state,
        "departmentMeta",
        json!({ "departmentMeta": meta }),
    );
    Ok(true)
}

pub(super) async fn order(
    State(writes): State<ConversationWrites>,
    headers: HeaderMap,
    method: Method,
    body: Body,
) -> Response {
    if method != Method::PUT {
        return one_room(writes, "order".to_owned(), headers, method, body).await;
    }
    let body = match body_json(body).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let Some(asked) = order_body(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "groupIds must be a non-empty array of distinct room ids",
        );
    };
    under_lease(writes, move |writes, lease| {
        let workspace = &writes.app.workspace;
        let mut state = workspace.state.lock().expect("workspace lock");
        let held = state.snapshot["groups"]
            .as_array()
            .expect("projected groups");
        let ids: Vec<String> = held
            .iter()
            .map(|room| text(room, "id").to_owned())
            .collect();
        if let Some(unknown) = asked.iter().find(|id| !ids.contains(id)) {
            return Err(bad(format!("unknown room: {unknown}")));
        }
        let next = reordered(&ids, &asked);
        omb_backend::registry::reorder_rooms(lease, &next).map_err(|cause| unsaved(&cause))?;
        let mut rooms = held.clone();
        rooms.sort_by_key(|room| next.iter().position(|id| room["id"] == id.as_str()));
        state.snapshot["groups"] = Value::Array(rooms);
        refresh(writes, &state.snapshot);
        workspace.publish_frame(&mut state, "groups.order", json!({ "groupIds": next }));
        Ok(answer(StatusCode::OK, json!({ "groupIds": next })))
    })
    .await
}

/// `{"groupIds": [...]}` and nothing else, each a name given once.
fn order_body(body: &Value) -> Option<Vec<String>> {
    let fields = body.as_object().filter(|fields| fields.len() == 1)?;
    let ids: Vec<String> = fields
        .get("groupIds")?
        .as_array()?
        .iter()
        .map(|id| id.as_str().filter(|id| !id.is_empty()).map(str::to_owned))
        .collect::<Option<_>>()?;
    let distinct: HashSet<&String> = ids.iter().collect();
    (!ids.is_empty() && distinct.len() == ids.len()).then_some(ids)
}

/// `reorderStable`: the named ones take, in the order given, the places they hold together.
fn reordered(all: &[String], asked: &[String]) -> Vec<String> {
    let mut moved = asked.iter();
    all.iter()
        .map(|id| {
            if asked.contains(id) {
                moved.next().unwrap_or(id).clone()
            } else {
                id.clone()
            }
        })
        .collect()
}

fn refresh(writes: &ConversationWrites, snapshot: &Snapshot) {
    writes.refresh_roster(
        snapshot["bots"].as_array().expect("projected bots"),
        snapshot["groups"].as_array().expect("projected groups"),
    );
}

pub(super) async fn one(
    State(writes): State<ConversationWrites>,
    Path(id): Path<String>,
    headers: HeaderMap,
    method: Method,
    body: Body,
) -> Response {
    one_room(writes, id, headers, method, body).await
}

async fn one_room(
    writes: ConversationWrites,
    id: String,
    headers: HeaderMap,
    method: Method,
    body: Body,
) -> Response {
    if !super::word(&id) || !matches!(method, Method::PATCH | Method::DELETE) {
        return no_route(&method, &format!("/api/groups/{id}"));
    }
    if method == Method::DELETE {
        return under_lease(writes, move |writes, lease| delete(writes, lease, &id)).await;
    }
    let body = match body_json(body).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    if headers.contains_key("x-openmausbot-companion") {
        let field = match body.as_object() {
            None => Some("body"),
            Some(fields) => fields
                .keys()
                .map(String::as_str)
                .find(|key| !PAIRED_FIELDS.contains(key)),
        };
        if let Some(field) = field {
            return refuse(
                StatusCode::FORBIDDEN,
                &format!("\"{field}\" is changed on your computer"),
            );
        }
    }
    under_lease(writes, move |writes, lease| {
        let roster = Roster::read(lease)?;
        let room = edit_room(writes, lease, &roster, &id, &body)?;
        Ok(answer(StatusCode::OK, json!({ "group": settings(&room) })))
    })
    .await
}

/// `isPersistentQuestionCard`.
fn plain_question(card: &Value) -> bool {
    const PROPOSALS: [&str; 7] = [
        "tool",
        "routineRequest",
        "skillRequest",
        "skillBatch",
        "profileRequest",
        "modelRequest",
        "teamSetupRequest",
    ];
    let set = |key: &str| truthy(&card[key]) && card[key] != "";
    card["requestType"] == "question"
        || set("questionRequest")
        || (!set("requestType") && !PROPOSALS.iter().any(|key| set(key)))
}

/// `channelTaskBlocked`: the room works, or one of its conversations holds a card of the person's.
fn blocked(writes: &ConversationWrites, room: &Value) -> io::Result<bool> {
    if shown_room(writes, text(room, "id"))
        .is_some_and(|room| !room["busyBotId"].is_null() || room["working"] == true)
    {
        return Ok(true);
    }
    for task in room["tasks"].as_array().into_iter().flatten() {
        let page = writes.history.full(text(task, "threadId"))?;
        if page.messages.iter().any(|message| {
            let card = &message["card"];
            message["kind"] == "options"
                && card["requestId"].as_str().is_some_and(|id| !id.is_empty())
                && !plain_question(card)
                && ["answered", "dismissed", "expired"]
                    .iter()
                    .all(|key| !truthy(&card[*key]))
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The enabled routines and live runs that act in a room, by the bot that leads each.
fn room_routines(lease: &WorkspaceLease, room: &str) -> io::Result<Vec<String>> {
    let file: Value = match std::fs::read(lease.directory().join("routines.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let here = |entry: &&Value| entry["target"] != "bot" && entry["groupId"] == room;
    let list = |key: &str| file[key].as_array().into_iter().flatten().filter(here);
    let routines =
        list("routines").filter(|one| truthy(&one["enabled"]) || truthy(&one["heldFor"]));
    let runs = list("runs").filter(|run| {
        matches!(
            run["status"].as_str(),
            Some("queued" | "running" | "waiting")
        )
    });
    Ok(routines
        .chain(runs)
        .map(|one| text(one, "botId").to_owned())
        .collect())
}

type Patch = Vec<(&'static str, Value)>;

/// `updateChannel`: the checked fields of a change, each a null where the room loses it.
fn patch_of(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    roster: &Roster,
    id: &str,
    body: &Value,
) -> Result<Patch, Refusal> {
    let Some(fields) = body.as_object() else {
        return Err(bad("body must be a JSON object"));
    };
    let Some(room) = roster.room(id) else {
        return Err(no(StatusCode::NOT_FOUND, "no such room"));
    };
    let dm = truthy(&room["dm"]);
    if ["memberIds", "defaultResponder", "bulletin"]
        .iter()
        .any(|key| fields.contains_key(*key))
        && blocked(writes, room).map_err(|cause| unsaved(&cause))?
    {
        return Err(no(
            StatusCode::CONFLICT,
            "this channel is working or waiting on you — finish that turn first",
        ));
    }
    let mut patch: Patch = Vec::new();
    if let Some(name) = fields.get("name") {
        let Some(name) = name.as_str().map(trim) else {
            return Err(bad("room name must be a string"));
        };
        if name.is_empty() {
            return Err(bad("room name must not be empty"));
        }
        if let Some(refusal) = name_refusal(name, "room") {
            return Err(refusal);
        }
        patch.push(("name", json!(name)));
    }
    if let Some(bulletin) = fields.get("bulletin") {
        let Some(bulletin) = bulletin.as_str() else {
            return Err(bad("bulletin must be a string"));
        };
        if js_length(bulletin) > BULLETIN_MAX {
            return Err(bad("bulletin must be at most 12000 characters"));
        }
        patch.push(("bulletin", json!(bulletin)));
    }
    if let Some(description) = fields.get("description") {
        let Some(description) = description.as_str().map(trim) else {
            return Err(bad("description must be a string"));
        };
        if description.contains(['\n', '\r']) {
            return Err(bad("description must be a single line"));
        }
        if js_length(description) > DESCRIPTION_MAX {
            return Err(bad("description must be at most 120 characters"));
        }
        patch.push(("description", text_or_null(description)));
    }
    if let Some(unread) = fields.get("unread") {
        if !unread.is_boolean() {
            return Err(bad("unread must be true or false"));
        }
        patch.push(("unread", unread.clone()));
    }
    let mut members: Vec<String> = room["memberIds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    if let Some(asked) = fields.get("memberIds") {
        if truthy(&room["peopleOnly"]) {
            return Err(bad("Bots cannot join a people-only group."));
        }
        if dm {
            return Err(bad("direct-message channels cannot change members"));
        }
        let next = roster
            .members(asked)
            .map_err(|error| bad(error.replacen("channel", "room", 1)))?;
        if !roster.all_open(&next) {
            return Err(no(StatusCode::NOT_IMPLEMENTED, RESTRICTED));
        }
        let leads = room_routines(lease, id).map_err(|cause| unsaved(&cause))?;
        if leads.iter().any(|lead| !next.contains(lead)) {
            return Err(no(
                StatusCode::CONFLICT,
                "pause or reassign this room's team-goal routine or scheduled message before removing its lead or responder",
            ));
        }
        members = next;
        patch.push(("memberIds", json!(members)));
    }
    if let Some(responder) = fields.get("defaultResponder") {
        let ids: Vec<&str> = members.iter().map(String::as_str).collect();
        let Some(responder) = checked_responder(responder, &ids) else {
            return Err(bad("invalid default responder"));
        };
        patch.push(("defaultResponder", responder));
    }
    if let Some(turns) = fields.get("turnsPerMember") {
        if dm {
            return Err(bad(
                "direct-message channels cannot change turns per member",
            ));
        }
        let Some(turns) = whole(turns, 1, MAX_TURNS_PER_MEMBER) else {
            return Err(bad("turnsPerMember must be a whole number from 1 to 5"));
        };
        patch.push(("turnsPerMember", json!(turns)));
    }
    if let Some(minutes) = fields.get("turnTimeoutMinutes") {
        if !dm {
            return Err(bad("set the turn limit on that conversation"));
        }
        let minutes = if minutes.is_null() {
            Value::Null
        } else if let Some(minutes) = whole(minutes, 1, MAX_TURN_MINUTES) {
            json!(minutes)
        } else {
            return Err(bad(
                "Turn limit must be a whole number from 1 to 1,440, or null to use the group default.",
            ));
        };
        patch.push(("turnTimeoutMinutes", minutes));
    }
    if let Some(cwd) = fields.get("cwd") {
        if dm {
            return Err(bad("direct-message channels cannot have a working folder"));
        }
        if room.get("pinnedCwd").is_some() {
            return Err(no(
                StatusCode::CONFLICT,
                "the room's working folder is fixed after its first turn",
            ));
        }
        let cwd = checked_cwd(cwd).map_err(bad)?;
        patch.push(("cwd", cwd.map_or(Value::Null, Value::String)));
    }
    if let Some(pinned) = fields.get("pinnedMessageId") {
        let pinned = match pinned {
            Value::Null => Value::Null,
            Value::String(id) if id.is_empty() => Value::Null,
            Value::String(id) if super::word(id) => json!(id),
            _ => return Err(bad("pinnedMessageId must be a message id")),
        };
        patch.push(("pinnedMessageId", pinned));
    }
    if let Some(section) = fields.get("section") {
        let section = match section {
            Value::Null => "",
            Value::String(section) => trim(section),
            _ => return Err(bad("section must be a string")),
        };
        if js_length(section) > SECTION_MAX {
            return Err(bad("section must be at most 60 characters"));
        }
        patch.push(("section", text_or_null(section)));
    }
    if let Some(reset) = fields.get("resetAudience") {
        if reset != true {
            return Err(bad("resetAudience must be true"));
        }
        return Err(no(StatusCode::NOT_IMPLEMENTED, NARROWED));
    }
    Ok(patch)
}

fn text_or_null(text: &str) -> Value {
    if text.is_empty() {
        Value::Null
    } else {
        json!(text)
    }
}

fn whole(value: &Value, least: u64, most: u64) -> Option<u64> {
    let number = value.as_f64()?;
    (number.fract() == 0.0 && (least as f64..=most as f64).contains(&number))
        .then_some(number as u64)
}

/// `store.patchGroup`: the room saved, the read state and pin of its open conversation with it, and the apps told.
/// `again`: they are told a second time, as the callers in `default-groups.ts` do.
fn change(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    roster: &Roster,
    id: &str,
    patch: &[(&'static str, Value)],
    again: bool,
) -> Result<Value, Refusal> {
    let missing = || no(StatusCode::NOT_FOUND, "no such room");
    let stored = roster.room(id).ok_or_else(missing)?;
    let mut next = stored.clone();
    set(&mut next, patch);
    let mut department = None;
    if let Some((_, Value::String(section))) = patch.iter().find(|(key, _)| *key == "section") {
        let known = department_file::read(lease.directory()).sections();
        if !known.contains(section) {
            if roster.bots.iter().any(|bot| truthy(&bot["chiefOfStaff"])) {
                return Err(no(
                    StatusCode::NOT_IMPLEMENTED,
                    omb_backend::cloud_send::made::CHIEFS,
                ));
            }
            department_file::register(lease.directory(), section)
                .map_err(|cause| unsaved(&cause))?;
            department = Some(section.clone());
        }
    }
    let active = text(stored, "threadId").to_owned();
    let mut of_task = Map::new();
    if !truthy(&stored["dm"]) {
        for (key, value) in patch {
            if matches!(*key, "unread" | "pinnedMessageId") {
                of_task.insert((*key).to_owned(), value.clone());
            }
        }
    }
    let mut unread = None;
    if of_task.contains_key("unread") {
        unread = Some(
            stored["tasks"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|task| {
                    if task["threadId"] == active.as_str() {
                        of_task["unread"] == true
                    } else {
                        truthy(&task["unread"])
                    }
                }),
        );
    }
    if !of_task.is_empty() {
        omb_backend::registry::patch_room_task(lease, id, &active, &of_task)
            .map_err(|cause| unsaved(&cause))?;
    }
    let settle = |record: &mut Value| {
        set(record, patch);
        if let Some(unread) = unread {
            record["unread"] = json!(unread);
        }
        if patch.iter().any(|(key, _)| *key == "memberIds") {
            prune_holds(record);
        }
    };
    omb_backend::registry::patch_room(lease, id, |record| {
        settle(record);
        true
    })
    .map_err(|cause| unsaved(&cause))?;

    let workspace = &writes.app.workspace;
    let mut state = workspace.state.lock().expect("workspace lock");
    if let Some(name) = department {
        state.snapshot["sections"]
            .as_array_mut()
            .expect("projected sections")
            .push(json!(name));
        let sections = state.snapshot["sections"].clone();
        workspace.publish_frame(&mut state, "sections", json!({ "sections": sections }));
    }
    let room = state.snapshot["groups"]
        .as_array_mut()
        .expect("projected groups")
        .iter_mut()
        .find(|room| room["id"] == id)
        .ok_or_else(missing)?;
    settle(room);
    // Always present on the wire, so a client's shallow merge clears a stale value.
    for key in ["description", "turnTimeoutMinutes"] {
        if room.get(key).is_none() {
            room[key] = Value::Null;
        }
    }
    if let Some(task) = room["tasks"]
        .as_array_mut()
        .and_then(|tasks| {
            tasks
                .iter_mut()
                .find(|task| task["threadId"] == active.as_str())
        })
        .and_then(Value::as_object_mut)
    {
        for (key, value) in of_task {
            if value.is_null() {
                task.shift_remove(&key);
            } else {
                task.insert(key, value);
            }
        }
    }
    if let Ok(absent) = room_chief_absent(room, &roster.bots) {
        room["chiefAbsent"] = absent;
    }
    let shown = room.clone();
    refresh(writes, &state.snapshot);
    for _ in 0..if again { 2 } else { 1 } {
        workspace.publish_frame(&mut state, "group", json!({ "group": settings(&shown) }));
    }
    Ok(shown)
}

/// `store.createGroupTask` with the fields its caller sets on it at once; the conversation as the apps show it.
pub(in crate::workspace) fn open_thread(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    room: &str,
    (title, activate): (&str, bool),
    fields: &Map<String, Value>,
) -> io::Result<Value> {
    let RoomTaskSave::Created(task) = create_room_task(lease, room, title, activate, None, None)?
    else {
        return Err(io::Error::other("the room takes no new thread"));
    };
    omb_backend::registry::patch_room_task(lease, room, &task.thread_id, fields)?;
    let mut task = serde_json::to_value(task)?;
    let shown = task.as_object_mut().expect("a task is an object");
    shown.extend(fields.clone());
    shown.insert("working".into(), json!(false));
    shown.insert("busyBotId".into(), Value::Null);
    let workspace = &writes.app.workspace;
    let mut state = workspace.state.lock().expect("workspace lock");
    let held = state.snapshot["groups"]
        .as_array_mut()
        .expect("projected groups")
        .iter_mut()
        .find(|held| held["id"] == room)
        .ok_or(io::ErrorKind::NotFound)?;
    held["tasks"]
        .as_array_mut()
        .expect("projected tasks")
        .insert(0, task.clone());
    if fields.get("unread") == Some(&json!(true)) {
        held["unread"] = json!(true);
    }
    let event = if activate {
        held["threadId"] = task["threadId"].clone();
        projection::group_snapshot_page(held, Default::default());
        limit_messages(held, DEFAULT_PAGE)
    } else {
        settings(held)
    };
    refresh(writes, &state.snapshot);
    workspace.publish_frame(&mut state, "group", json!({ "group": event }));
    Ok(task)
}

/// `pruneRoomHolds`.
fn prune_holds(room: &mut Value) {
    let members = room["memberIds"].clone();
    let stays = |id: &str| {
        members
            .as_array()
            .is_some_and(|members| members.iter().any(|member| member == id))
    };
    for key in ["holds", "heldMessages"] {
        if let Some(map) = room.get_mut(key).and_then(Value::as_object_mut) {
            map.retain(|id, _| stays(id));
        }
    }
}

fn delete(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    id: &str,
) -> Result<Response, Refusal> {
    let roster = Roster::read(lease)?;
    let Some(room) = roster.room(id) else {
        return Err(no(StatusCode::NOT_FOUND, "no such room"));
    };
    if shown_room(writes, id)
        .is_some_and(|room| !room["busyBotId"].is_null() || room["working"] == true)
    {
        return Err(no(
            StatusCode::CONFLICT,
            "this channel is working — stop that turn first",
        ));
    }
    if !room_routines(lease, id)
        .map_err(|cause| unsaved(&cause))?
        .is_empty()
    {
        return Err(no(StatusCode::NOT_IMPLEMENTED, ROUTINES));
    }
    let threads: HashSet<String> = std::iter::once(&room["threadId"])
        .chain(
            room["tasks"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|task| &task["threadId"]),
        )
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let everyone = room["defaultKind"] == "team" && !truthy(&room["dm"]);
    // Recorded before the room goes, so a failed write leaves the room in place to retry.
    let marked = everyone
        && department_file::set_everyone_removed(lease.directory(), true)
            .map_err(|cause| unsaved(&cause))?;
    if let Err(cause) = omb_backend::registry::delete_room(lease, id) {
        if marked
            && let Err(cause) = department_file::set_everyone_removed(lease.directory(), false)
        {
            eprintln!("the team room's removal could not be taken back: {cause}");
        }
        return Err(unsaved(&cause));
    }
    let threads: Vec<String> = threads.into_iter().collect();
    // The room is gone from the list now, so what cannot be cleaned up is only left behind, never shown.
    if let Err(cause) = writes
        .writable
        .messages()
        .delete_bot_data(lease, id, &threads)
    {
        eprintln!("a deleted room's messages were not all removed: {cause}");
    }
    for thread in threads.iter().filter(|thread| super::word(thread)) {
        for file in [
            format!("messages-{thread}.json"),
            format!("messages-{thread}.json.imported"),
            format!("events/{thread}.ndjson"),
            format!("native/{thread}.ndjson"),
        ] {
            let _ = std::fs::remove_file(lease.directory().join(file));
        }
    }
    let workspace = &writes.app.workspace;
    let mut state = workspace.state.lock().expect("workspace lock");
    state.snapshot["groups"]
        .as_array_mut()
        .expect("projected groups")
        .retain(|room| room["id"] != id);
    refresh(writes, &state.snapshot);
    workspace.publish_frame(&mut state, "group.deleted", json!({ "groupId": id }));
    if marked {
        let meta = &mut state.snapshot["departmentMeta"];
        if let Some(meta) = meta.as_object_mut() {
            meta.insert("everyoneRemoved".into(), json!(true));
        }
        let meta = meta.clone();
        workspace.publish_frame(
            &mut state,
            "departmentMeta",
            json!({ "departmentMeta": meta }),
        );
    }
    Ok(answer(StatusCode::OK, json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roster() -> Roster {
        Roster {
            bots: vec![
                json!({"id": "a", "name": "Ann", "section": " Ops "}),
                json!({"id": "b", "name": "Bo", "section": "Sales", "chiefOfStaff": true}),
                json!({"id": "old", "name": "Old", "hidden": true}),
                json!({"id": "own", "name": "Own", "defaultBot": {}}),
                json!({"id": "shy", "name": "Shy", "visibility": "admins"}),
            ],
            rooms: vec![
                json!({"id": "r", "name": "Everyone", "memberIds": ["a"]}),
                json!({"id": "d", "name": "Everyone Group", "dm": true}),
            ],
        }
    }

    #[test]
    fn members_are_known_bots_named_once() {
        let roster = roster();
        assert_eq!(
            roster.members(&json!(["a", "link-x", "a", "old"])).unwrap(),
            ["a", "old"]
        );
        for (asked, why) in [
            (json!("a"), "memberIds must be a list of bot IDs"),
            (json!(["a", "x"]), "unknown channel member: x"),
            (json!([5]), "unknown channel member: 5"),
            (json!([]), "a channel needs at least one bot"),
            (json!(["link-x"]), "a channel needs at least one bot"),
            (
                json!(["old"]),
                "a channel needs at least one active bot — every member given is archived",
            ),
        ] {
            assert_eq!(roster.members(&asked).unwrap_err(), why);
        }
    }

    #[test]
    fn a_bot_that_is_not_open_to_everyone_joins_no_room_here() {
        let roster = roster();
        assert!(roster.all_open(&["a".into(), "b".into()]));
        assert!(!roster.all_open(&["a".into(), "shy".into()]));
        let asked = json!({"sections": ["Ops", "Sales"], "botIds": ["a", "shy"]});
        let refusal = cross_draft(&roster, &asked).err().expect("refused");
        assert_eq!(refusal.0, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(
            team_wide(&roster)
                .iter()
                .map(|bot| text(bot, "id"))
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
    }

    #[test]
    fn a_cross_department_room_is_named_for_its_departments_and_led_by_a_chief() {
        let draft = cross_draft(
            &roster(),
            &json!({"sections": ["Ops", " Sales ", "Ops", ""]}),
        )
        .ok()
        .expect("a draft");
        assert_eq!(draft.name, "Ops ↔ Sales");
        assert_eq!(draft.members, ["a", "b"]);
        assert_eq!(draft.responder, json!({"kind": "member", "botId": "b"}));
        assert!(draft.cross_department);
    }

    #[test]
    fn a_taken_name_is_told_apart_and_a_direct_chat_takes_none() {
        assert_eq!(roster().unique_name("everyone"), "everyone Group");
        assert_eq!(roster().unique_name("Lunch"), "Lunch");
    }

    #[test]
    fn a_new_room_is_named_for_its_bots() {
        assert_eq!(new_room_name(&["Otto"], &[]), "Otto");
        assert_eq!(
            new_room_name(&["Otto", " Juni  per "], &[]),
            "Otto & Juni per"
        );
        assert_eq!(new_room_name(&["A", "B", "C"], &[]), "A, B & C");
        assert_eq!(new_room_name(&["A", "B", "C", "D", "E"], &[]), "A, B, C +2");
        assert_eq!(new_room_name(&["Otto"], &["Otto", "Otto 2"]), "Otto 3");
        let long = "x".repeat(60);
        assert_eq!(new_room_name(&[&long, &long], &[]), format!("{long} +1"));
    }

    #[test]
    fn a_new_order_moves_only_the_named_rooms_among_their_places() {
        let ids = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            reordered(&ids(&["a", "b", "c", "d"]), &ids(&["d", "b"])),
            ["a", "d", "c", "b"]
        );
        for refused in [
            json!({}),
            json!({"groupIds": []}),
            json!({"groupIds": ["a", "a"]}),
            json!({"groupIds": ["a", ""]}),
            json!({"groupIds": ["a", 1]}),
            json!({"groupIds": ["a"], "x": 1}),
            json!(["a"]),
        ] {
            assert!(order_body(&refused).is_none(), "{refused}");
        }
        assert_eq!(order_body(&json!({"groupIds": ["a"]})).unwrap(), ["a"]);
    }

    #[test]
    fn an_open_approval_blocks_a_room_and_a_question_does_not() {
        assert!(plain_question(&json!({"requestType": "question"})));
        assert!(plain_question(&json!({"questionRequest": {"version": 1}})));
        assert!(plain_question(&json!({"requestId": "r"})));
        assert!(!plain_question(&json!({"requestId": "r", "tool": "Bash"})));
        assert!(!plain_question(&json!({"requestType": "permission"})));
        assert!(!plain_question(&json!({"skillRequest": {}})));
    }

    #[test]
    fn a_routine_or_a_live_run_holds_the_room_it_acts_in() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("data-format.json"), r#"{"format":2}"#).unwrap();
        let file = json!({
            "routines": [
                {"target": "room-goal", "groupId": "r", "botId": "a", "enabled": true},
                {"target": "room-goal", "groupId": "r", "botId": "off", "enabled": false},
                {"target": "bot", "groupId": "r", "botId": "direct", "enabled": true},
                {"target": "room-goal", "groupId": "other", "botId": "else", "enabled": true},
            ],
            "runs": [
                {"target": "room", "groupId": "r", "botId": "b", "status": "waiting"},
                {"target": "room", "groupId": "r", "botId": "done", "status": "completed"},
            ],
        });
        std::fs::write(dir.path().join("routines.json"), file.to_string()).unwrap();
        let lease = WorkspaceLease::acquire(dir.path()).unwrap();
        assert_eq!(room_routines(&lease, "r").unwrap(), ["a", "b"]);
        assert!(room_routines(&lease, "none").unwrap().is_empty());
        std::fs::write(dir.path().join("routines.json"), "{broken").unwrap();
        assert!(room_routines(&lease, "r").is_err());
    }

    #[test]
    fn a_member_that_leaves_takes_its_hold_and_held_messages_along() {
        let mut room = json!({
            "memberIds": ["a"], "holds": {"a": {"at": 1}, "b": {"at": 2}}, "heldMessages": {"b": 3},
        });
        prune_holds(&mut room);
        assert_eq!(room["holds"], json!({"a": {"at": 1}}));
        assert_eq!(room["heldMessages"], json!({}));
    }
}
