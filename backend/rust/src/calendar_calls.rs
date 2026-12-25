//! Scheduled calls as pinned Node's `CalendarCallManager` keeps them in `calendar-calls.json`: listed, made, changed and
//! deleted. This backend places no call when one falls due.

use crate::routines::schedule::{Refused, clock_minutes, next_occurrence};
use crate::routines::{js_json_number, js_to_string, safe_integer};
use jiff::tz::TimeZone;
use serde_json::{Map, Value, json};

pub const FILE: &str = "calendar-calls.json";
const MAX_BOTS: usize = 100;
const MAX_ATTACHMENTS: usize = 50;
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

fn bad(message: &str) -> Refused {
    Refused::Status(400, message.to_owned())
}

fn trim(text: &str) -> &str {
    crate::js_data::trim(text)
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `String.prototype.slice(0, units)`; a cut inside a surrogate pair cannot be written as Node writes it.
fn cut(text: &str, most: usize) -> Result<String, Refused> {
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        if used + c.len_utf16() > most {
            if used < most {
                return Err(Refused::Unsupported("a text cut inside a character"));
            }
            break;
        }
        used += c.len_utf16();
        out.push(c);
    }
    Ok(out)
}

/// `String(value ?? "")`.
fn text_of(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(value) => js_to_string(value),
    }
}

/// `value ?? fallback`.
fn or<'a>(value: Option<&'a Value>, fallback: Option<&'a Value>) -> Option<&'a Value> {
    match value {
        None | Some(Value::Null) => fallback,
        some => some,
    }
}

fn finite(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite())
}

fn whole(value: &Value) -> Option<f64> {
    safe_integer(value)
}

/// `scheduleSchema`, then `cleanSchedule`'s sorted days.
fn schedule(value: Option<&Value>) -> Option<Value> {
    let fields = value?.as_object()?;
    match fields.get("type")?.as_str()? {
        "once" => {
            let at = fields.get("at")?;
            finite(at)?;
            Some(json!({ "type": "once", "at": at }))
        }
        "daily" => {
            let time = fields.get("time")?.as_str()?;
            clock_minutes(time)?;
            let days = fields.get("weekdays")?.as_array()?;
            if !(1..=7).contains(&days.len()) {
                return None;
            }
            let mut out: Vec<i64> = Vec::new();
            for day in days {
                let day = whole(day).filter(|d| (0.0..=6.0).contains(d))? as i64;
                if !out.contains(&day) {
                    out.push(day);
                }
            }
            out.sort_unstable();
            Some(json!({ "type": "daily", "time": time, "weekdays": out }))
        }
        _ => None,
    }
}

fn bounded(value: Option<&Value>, most: usize, trimmed: bool) -> Option<String> {
    let text = value?.as_str()?;
    let text = if trimmed { trim(text) } else { text };
    (1..=most).contains(&units(text)).then(|| text.to_owned())
}

/// `attachmentSchema`: strings trimmed, keys in the schema's order.
fn attachment(value: &Value) -> Option<Map<String, Value>> {
    let fields = value.as_object()?;
    let id = bounded(fields.get("id"), 200, true)?;
    let name = bounded(fields.get("name"), 255, true)?;
    let path = bounded(fields.get("path"), 4_096, true)?;
    let size = fields.get("size")?;
    whole(size).filter(|n| *n >= 0.0 && *n <= MAX_SAFE)?;
    let kind = fields
        .get("kind")?
        .as_str()
        .filter(|k| matches!(*k, "file" | "image"))?;
    Some(Map::from_iter([
        ("id".to_owned(), id.into()),
        ("name".to_owned(), name.into()),
        ("path".to_owned(), path.into()),
        ("size".to_owned(), size.clone()),
        ("kind".to_owned(), kind.into()),
    ]))
}

fn clean_attachments(value: Option<&Value>) -> Result<Vec<Value>, Refused> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let items = value
        .as_array()
        .filter(|items| items.len() <= MAX_ATTACHMENTS)
        .ok_or_else(|| bad(&format!("Add no more than {MAX_ATTACHMENTS} attachments")))?;
    let mut ids: Vec<String> = Vec::new();
    items
        .iter()
        .map(|candidate| {
            let parsed = attachment(candidate)
                .filter(|a| !a["name"].as_str().unwrap_or("").contains('\0'))
                .filter(|a| !a["path"].as_str().unwrap_or("").contains('\0'))
                .ok_or_else(|| bad("Choose a valid attachment"))?;
            let id = parsed["id"].as_str().unwrap_or("").to_owned();
            if ids.contains(&id) {
                return Err(bad("Each attachment must be unique"));
            }
            ids.push(id);
            Ok(Value::Object(parsed))
        })
        .collect()
}

/// The fields `cleanInput` reads, as `input.<field>` would read them.
pub struct Input<'a> {
    pub name: Option<&'a Value>,
    pub description: Option<&'a Value>,
    pub bot_ids: Option<&'a Value>,
    pub schedule: Option<&'a Value>,
    pub duration: Option<&'a Value>,
    pub attachments: Option<&'a Value>,
}

impl<'a> Input<'a> {
    /// A request body; `null` throws as reading a property of null does.
    fn of(body: &'a Value, first: &str) -> Result<Self, Refused> {
        if body.is_null() {
            return Err(bad(&format!(
                "Cannot read properties of null (reading '{first}')"
            )));
        }
        let field = |key: &str| body.as_object().and_then(|fields| fields.get(key));
        Ok(Self {
            name: field("name"),
            description: field("description"),
            bot_ids: field("botIds"),
            schedule: field("schedule"),
            duration: field("durationMinutes"),
            attachments: field("attachments"),
        })
    }
}

/// `cleanInput`, its checks in Node's order; the fields in the order a call keeps them.
fn clean_input(
    input: &Input,
    exists: &dyn Fn(&str) -> bool,
) -> Result<Map<String, Value>, Refused> {
    let name = cut(trim(&text_of(input.name)), 120)?;
    let description = cut(trim(&text_of(input.description)), 20_000)?;
    if name.is_empty() {
        return Err(bad("Give the call a title"));
    }
    let ids = input
        .bot_ids
        .and_then(Value::as_array)
        .ok_or_else(|| bad("Add at least one bot"))?;
    let mut bot_ids: Vec<String> = Vec::new();
    for id in ids {
        let id = trim(&text_of(Some(id))).to_owned();
        if !id.is_empty() && !bot_ids.contains(&id) {
            bot_ids.push(id);
        }
    }
    if bot_ids.is_empty() {
        return Err(bad("Add at least one bot"));
    }
    if bot_ids.len() > MAX_BOTS {
        return Err(bad(&format!("Add no more than {MAX_BOTS} bots")));
    }
    if bot_ids.iter().any(|id| !exists(id)) {
        return Err(bad("One or more bots no longer exist"));
    }
    let duration = match input.duration {
        None | Some(Value::Null) => json!(30),
        Some(value) => value.clone(),
    };
    if !whole(&duration).is_some_and(|n| (5.0..=240.0).contains(&n)) {
        return Err(bad("Call duration must be between 5 and 240 minutes"));
    }
    let schedule = schedule(input.schedule).ok_or_else(|| bad("Choose a valid call schedule"))?;
    let attachments = clean_attachments(input.attachments)?;
    Ok(Map::from_iter([
        ("name".to_owned(), name.into()),
        ("description".to_owned(), description.into()),
        ("botIds".to_owned(), json!(bot_ids)),
        ("schedule".to_owned(), schedule),
        ("durationMinutes".to_owned(), duration),
        ("attachments".to_owned(), Value::Array(attachments)),
    ]))
}

fn initial(schedule: &Value, now: f64, zone: &TimeZone) -> Value {
    if schedule["type"] == "once" {
        return schedule["at"].clone();
    }
    next_occurrence(schedule, now, zone).map_or(Value::Null, js_json_number)
}

fn loaded_occurrence(schedule: &Value, now: f64, zone: &TimeZone) -> Value {
    if schedule["type"] == "once" {
        return match finite(&schedule["at"]) {
            Some(at) if at > now => schedule["at"].clone(),
            _ => Value::Null,
        };
    }
    next_occurrence(schedule, now, zone).map_or(Value::Null, js_json_number)
}

fn nonnegative(value: &Value) -> bool {
    finite(value).is_some_and(|n| n >= 0.0)
}

/// `callSchema` as zod gives it back: known keys in the schema's order, a missing optional key left out.
fn parse_call(candidate: &Value) -> Option<Map<String, Value>> {
    let fields = candidate.as_object()?;
    let id = fields.get("id")?.as_str().filter(|id| !id.is_empty())?;
    let name = fields.get("name")?.as_str()?;
    let description = fields.get("description")?.as_str()?;
    let bot_ids = fields.get("botIds")?.as_array()?;
    if !(1..=MAX_BOTS).contains(&bot_ids.len())
        || bot_ids
            .iter()
            .any(|id| id.as_str().is_none_or(str::is_empty))
    {
        return None;
    }
    let schedule = schedule_as_stored(fields.get("schedule"))?;
    let duration = fields.get("durationMinutes")?;
    whole(duration).filter(|n| (5.0..=240.0).contains(n))?;
    let attachments = fields.get("attachments")?.as_array()?;
    if attachments.len() > MAX_ATTACHMENTS {
        return None;
    }
    let attachments: Vec<Value> = attachments
        .iter()
        .map(|a| attachment(a).map(Value::Object))
        .collect::<Option<_>>()?;
    let mut call = Map::new();
    call.insert("id".into(), id.into());
    call.insert("name".into(), name.into());
    call.insert("description".into(), description.into());
    call.insert("botIds".into(), Value::Array(bot_ids.clone()));
    call.insert("schedule".into(), schedule);
    call.insert("durationMinutes".into(), duration.clone());
    call.insert("attachments".into(), Value::Array(attachments));
    if let Some(room) = fields.get("roomId") {
        call.insert(
            "roomId".into(),
            room.as_str().filter(|r| !r.is_empty())?.into(),
        );
    }
    if let Some(next) = fields.get("nextRunAt") {
        if !next.is_null() && !nonnegative(next) {
            return None;
        }
        call.insert("nextRunAt".into(), next.clone());
    }
    for key in ["createdAt", "updatedAt"] {
        let at = fields.get(key).filter(|v| nonnegative(v))?;
        call.insert(key.into(), at.clone());
    }
    Some(call)
}

/// `scheduleSchema` without `cleanSchedule`: the days kept as written.
fn schedule_as_stored(value: Option<&Value>) -> Option<Value> {
    let fields = value?.as_object()?;
    schedule(value)?;
    Some(match fields["type"].as_str()? {
        "once" => json!({ "type": "once", "at": fields["at"] }),
        _ => json!({ "type": "daily", "time": fields["time"], "weekdays": fields["weekdays"] }),
    })
}

fn same_roster(left: &Value, right: &Value) -> bool {
    match (left.as_array(), right.as_array()) {
        (Some(left), Some(right)) => {
            left.len() == right.len() && right.iter().all(|id| left.contains(id))
        }
        _ => false,
    }
}

/// `pairedDeviceAttachments`: a phone never names a file on the host; it may clear them.
pub fn paired_device_attachments(body: &Value) -> bool {
    match body
        .as_object()
        .and_then(|fields| fields.get("attachments"))
    {
        None => false,
        Some(Value::Array(items)) => !items.is_empty(),
        Some(_) => true,
    }
}

/// `calendarAudienceConflict` where every bot it compares is open to everyone, which has no conflict whatever the
/// departments say. Any other roster needs the department rosters this backend does not read.
pub fn audience_conflict(body: &Value, bots: &[Value]) -> Result<(), Refused> {
    let Some(ids) = body
        .as_object()
        .and_then(|f| f.get("botIds"))
        .and_then(Value::as_array)
    else {
        return Ok(());
    };
    if ids.len() < 2 || ids.iter().any(|id| !id.is_string()) {
        return Ok(());
    }
    let members: Vec<&Value> = ids
        .iter()
        .filter_map(|id| bots.iter().find(|bot| bot.get("id") == Some(id)))
        .collect();
    let open = |bot: &&Value| {
        matches!(
            crate::cloud_send::audience::stored(bot.get("visibility").unwrap_or(&Value::Null)),
            crate::cloud_send::audience::Visibility::Everyone
        )
    };
    if members.len() >= 2 && !members.iter().all(open) {
        return Err(Refused::Unsupported("bots that are not open to everyone"));
    }
    Ok(())
}

#[derive(Clone, Debug, Default)]
pub struct Calls {
    calls: Vec<Map<String, Value>>,
}

impl Calls {
    /// What Node reads at start, and whether a call lacked its next time (Node then writes the file again).
    pub fn load(text: Option<&str>, now: f64, zone: &TimeZone) -> (Self, bool) {
        let file: Option<Value> = text.and_then(|text| serde_json::from_str(text).ok());
        let Some(rows) = file
            .as_ref()
            .and_then(Value::as_object)
            .filter(|file| file.get("version").and_then(Value::as_f64) == Some(1.0))
            .and_then(|file| file.get("calls"))
            .and_then(Value::as_array)
        else {
            return (Self::default(), false);
        };
        let mut migrated = false;
        let calls = rows
            .iter()
            .filter_map(parse_call)
            .map(|mut call| {
                if !call.contains_key("nextRunAt") {
                    migrated = true;
                    let next = loaded_occurrence(&call["schedule"], now, zone);
                    call.insert("nextRunAt".into(), next);
                }
                call
            })
            .collect();
        (Self { calls }, migrated)
    }

    pub fn list(&self) -> Value {
        Value::Array(self.calls.iter().cloned().map(Value::Object).collect())
    }

    pub fn get(&self, id: &str) -> Option<&Map<String, Value>> {
        self.calls.iter().find(|call| call["id"] == id)
    }

    pub fn create(
        &mut self,
        body: &Value,
        id: String,
        now: f64,
        zone: &TimeZone,
        exists: &dyn Fn(&str) -> bool,
    ) -> Result<Value, Refused> {
        let clean = clean_input(&Input::of(body, "name")?, exists)?;
        let next = initial(&clean["schedule"], now, zone);
        let mut call = Map::new();
        call.insert("id".into(), id.into());
        call.extend(clean);
        call.insert("nextRunAt".into(), next);
        call.insert("createdAt".into(), js_json_number(now));
        call.insert("updatedAt".into(), js_json_number(now));
        self.calls.push(call.clone());
        Ok(Value::Object(call))
    }

    /// None when no call has this id.
    pub fn update(
        &mut self,
        id: &str,
        body: &Value,
        now: f64,
        zone: &TimeZone,
        exists: &dyn Fn(&str) -> bool,
    ) -> Result<Option<Value>, Refused> {
        let Some(index) = self.calls.iter().position(|call| call["id"] == id) else {
            return Ok(None);
        };
        let previous = &self.calls[index];
        let patch = Input::of(body, "name")?;
        let merged = Input {
            name: or(patch.name, previous.get("name")),
            description: or(patch.description, previous.get("description")),
            bot_ids: or(patch.bot_ids, previous.get("botIds")),
            schedule: or(patch.schedule, previous.get("schedule")),
            duration: or(patch.duration, previous.get("durationMinutes")),
            attachments: or(patch.attachments, previous.get("attachments")),
        };
        let clean = clean_input(&merged, exists)?;
        let roster_changed = crate::routines::object::truthy(patch.bot_ids)
            && !same_roster(&clean["botIds"], &previous["botIds"]);
        let room = previous.get("roomId").filter(|_| !roster_changed).cloned();
        let next = initial(&clean["schedule"], now, zone);
        let mut call = Map::new();
        call.insert("id".into(), previous["id"].clone());
        call.extend(clean);
        if let Some(room) = room {
            call.insert("roomId".into(), room);
        }
        call.insert("nextRunAt".into(), next);
        call.insert("createdAt".into(), previous["createdAt"].clone());
        call.insert("updatedAt".into(), js_json_number(now));
        self.calls[index] = call.clone();
        Ok(Some(Value::Object(call)))
    }

    /// `calls.switchOff`: true where the call had a next time, which it has no longer.
    pub fn switch_off(&mut self, id: &str, now: f64) -> bool {
        let Some(call) = self.calls.iter_mut().find(|call| {
            call.get("id").is_some_and(|one| one == id)
                && call.get("nextRunAt").is_some_and(|next| !next.is_null())
        }) else {
            return false;
        };
        call.insert("nextRunAt".into(), Value::Null);
        call.insert("updatedAt".into(), js_json_number(now));
        true
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.calls.len();
        self.calls.retain(|call| call["id"] != id);
        self.calls.len() != before
    }

    /// `JSON.stringify({ version: 1, calls }, null, 2)`.
    pub fn file_text(&self) -> String {
        crate::webhooks::js_json::pretty(&json!({ "version": 1, "calls": self.list() }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: f64 = 1_800_000_000_000.0;

    fn zone() -> TimeZone {
        TimeZone::UTC
    }

    fn exists(id: &str) -> bool {
        matches!(id, "b1" | "b2")
    }

    fn make(calls: &mut Calls, body: Value) -> Result<Value, Refused> {
        calls.create(&body, "c1".into(), NOW, &zone(), &exists)
    }

    #[test]
    fn a_new_call_is_written_in_node_s_layout() {
        let mut calls = Calls::default();
        let call = make(
            &mut calls,
            json!({ "name": "  Standup ", "botIds": [" b1", "b1", ""], "schedule": { "type": "daily", "time": "09:30", "weekdays": [5, 1, 1], "x": 1 }, "extra": true }),
        )
        .unwrap();
        assert_eq!(
            call.as_object().unwrap().keys().collect::<Vec<_>>(),
            [
                "id",
                "name",
                "description",
                "botIds",
                "schedule",
                "durationMinutes",
                "attachments",
                "nextRunAt",
                "createdAt",
                "updatedAt"
            ]
        );
        assert_eq!(call["name"], "Standup");
        assert_eq!(call["botIds"], json!(["b1"]));
        assert_eq!(
            call["schedule"],
            json!({ "type": "daily", "time": "09:30", "weekdays": [1, 5] })
        );
        assert_eq!(call["durationMinutes"], 30);
        assert!(calls.file_text().starts_with("{\n  \"version\": 1,\n  \"calls\": [\n    {\n      \"id\": \"c1\",\n      \"name\": \"Standup\","));
    }

    #[test]
    fn refusals_carry_node_s_words_in_node_s_order() {
        let mut calls = Calls::default();
        let words = |body: Value, calls: &mut Calls| match make(calls, body) {
            Err(Refused::Status(400, words)) => words,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            words(Value::Null, &mut calls),
            "Cannot read properties of null (reading 'name')"
        );
        assert_eq!(words(json!([]), &mut calls), "Give the call a title");
        assert_eq!(
            words(json!({ "name": "x" }), &mut calls),
            "Add at least one bot"
        );
        assert_eq!(
            words(json!({ "name": "x", "botIds": ["zz"] }), &mut calls),
            "One or more bots no longer exist"
        );
        assert_eq!(
            words(
                json!({ "name": "x", "botIds": ["b1"], "durationMinutes": "30" }),
                &mut calls
            ),
            "Call duration must be between 5 and 240 minutes"
        );
        assert_eq!(
            words(json!({ "name": "x", "botIds": ["b1"] }), &mut calls),
            "Choose a valid call schedule"
        );
        let once = json!({ "type": "once", "at": NOW });
        assert_eq!(
            words(
                json!({ "name": "x", "botIds": ["b1"], "schedule": once, "attachments": [{ "id": "a", "name": "n\u{0}", "path": "/p", "size": 1, "kind": "file" }] }),
                &mut calls
            ),
            "Choose a valid attachment"
        );
        let file = json!({ "id": "a", "name": "n", "path": "/p", "size": 1, "kind": "file" });
        assert_eq!(
            words(
                json!({ "name": "x", "botIds": ["b1"], "schedule": once, "attachments": [file, file] }),
                &mut calls
            ),
            "Each attachment must be unique"
        );
        assert!(calls.list().as_array().unwrap().is_empty());
    }

    #[test]
    fn a_change_keeps_the_room_unless_the_roster_changes() {
        let text = r#"{"version":1,"calls":[{"id":"c1","name":"n","description":"","botIds":["b1","b2"],"schedule":{"type":"once","at":1},"durationMinutes":30,"attachments":[],"roomId":"r1","nextRunAt":null,"createdAt":1,"updatedAt":1}]}"#;
        let (mut calls, migrated) = Calls::load(Some(text), NOW, &zone());
        assert!(!migrated);
        let kept = calls
            .update("c1", &json!("x"), NOW, &zone(), &exists)
            .unwrap()
            .unwrap();
        assert_eq!(kept["roomId"], "r1");
        assert_eq!(kept["nextRunAt"], 1);
        let kept = calls
            .update(
                "c1",
                &json!({ "botIds": ["b2", "b1"] }),
                NOW,
                &zone(),
                &exists,
            )
            .unwrap()
            .unwrap();
        assert_eq!(kept["roomId"], "r1");
        let moved = calls
            .update("c1", &json!({ "botIds": ["b1"] }), NOW, &zone(), &exists)
            .unwrap()
            .unwrap();
        assert!(moved.get("roomId").is_none());
        assert!(
            calls
                .update("nope", &json!({}), NOW, &zone(), &exists)
                .unwrap()
                .is_none()
        );
        assert!(calls.remove("c1"));
        assert!(!calls.remove("c1"));
    }

    #[test]
    fn loading_drops_bad_rows_and_appends_a_missing_next_time() {
        let text = r#"{"version":1,"calls":[{"id":"c1","name":"n","description":"","botIds":["b1"],"schedule":{"type":"once","at":1},"durationMinutes":30,"attachments":[{"kind":"file","id":" a ","name":"n","path":"/p","size":1}],"createdAt":1,"updatedAt":1,"junk":1},{"id":"c2","roomId":null}]}"#;
        let (calls, migrated) = Calls::load(Some(text), NOW, &zone());
        assert!(migrated);
        let rows = calls.list();
        assert_eq!(rows.as_array().unwrap().len(), 1);
        let row = rows[0].as_object().unwrap();
        assert_eq!(row.keys().next_back().unwrap(), "nextRunAt");
        assert_eq!(row["nextRunAt"], Value::Null);
        assert_eq!(
            row["attachments"][0],
            json!({ "id": "a", "name": "n", "path": "/p", "size": 1, "kind": "file" })
        );
        assert!(
            Calls::load(Some("{\"version\":2,\"calls\":[]}"), NOW, &zone())
                .0
                .list()
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_phone_may_only_clear_attachments() {
        assert!(!paired_device_attachments(&json!({})));
        assert!(!paired_device_attachments(&json!({ "attachments": [] })));
        assert!(paired_device_attachments(&json!({ "attachments": null })));
        assert!(paired_device_attachments(&json!({ "attachments": [{}] })));
        assert!(!paired_device_attachments(&Value::Null));
    }

    #[test]
    fn rooms_of_open_bots_have_no_conflict_and_others_are_not_decided_here() {
        let bots = [
            json!({ "id": "b1" }),
            json!({ "id": "b2", "visibility": "everyone" }),
            json!({ "id": "b3", "visibility": "admins" }),
        ];
        assert!(audience_conflict(&json!({ "botIds": ["b1", "b2"] }), &bots).is_ok());
        assert!(audience_conflict(&json!({ "botIds": ["b1", "b3"] }), &bots).is_err());
        assert!(audience_conflict(&json!({ "botIds": ["b3", "zz"] }), &bots).is_ok());
        assert!(audience_conflict(&json!({ "botIds": ["b3", 1] }), &bots).is_ok());
    }
}
