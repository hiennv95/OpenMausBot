//! The routines and webhooks a move carries: what a summary lists, what a key reads, and the row an arrival makes.
//! Pinned Node: server/cloud-send-kinds.ts. Calls and app events are not kept by this server.

use super::manifest::{canonical_json, sha256_24};
use super::restore::{Paths, Unsupported};
use serde_json::{Map, Value, json};
use std::sync::atomic::{AtomicU64, Ordering};

const ROUTINE_FIELDS: [&str; 23] = [
    "name",
    "prompt",
    "target",
    "botId",
    "botIds",
    "groupId",
    "runOn",
    "schedule",
    "durationMinutes",
    "timeoutMinutes",
    "attachments",
    "continuity",
    "sameConversation",
    "modelSelection",
    "overlap",
    "runOnStartup",
    "pushLine",
    "sourceThreadId",
    "resultsThreadId",
    "createdAt",
    "checks",
    "access",
    "deliver",
];
const WEBHOOK_FIELDS: [&str; 12] = [
    "name",
    "prompt",
    "botId",
    "runOn",
    "delivery",
    "groupId",
    "eventTypes",
    "payloadFilter",
    "maxPendingRuns",
    "sameConversation",
    "resultsThreadId",
    "createdAt",
];
const TEXTS: [&str; 4] = ["prompt", "description", "output", "error"];
/// Where both servers name their own data folder when they compare a definition.
const SHARED_ROOT: &str = "/omb-data";

const FINISHED: [&str; 4] = ["completed", "failed", "cancelled", "missed"];
/// `putSchema`'s own cap, which is also the most runs Node's store holds.
pub const MAX_RUNS: usize = 2_000;

static STAMP: AtomicU64 = AtomicU64::new(0);

/// Says that a store of routines or webhooks was rewritten behind the routes that keep it in memory.
pub fn stamp() {
    STAMP.fetch_add(1, Ordering::SeqCst);
}

pub fn stamped() -> u64 {
    STAMP.load(Ordering::SeqCst)
}

fn pick(source: &Value, names: &[&str]) -> Map<String, Value> {
    names
        .iter()
        .filter_map(|name| Some(((*name).to_owned(), source.get(*name)?.clone())))
        .collect()
}

/// A record with the sender's folder named as `to`, in its path fields and its prose.
pub fn rebased(value: &mut Value, from: &str, to: &str) -> Result<(), Unsupported> {
    let Some(paths) = Paths::new(from, to)? else {
        return Ok(());
    };
    paths.fields(value);
    if let Some(record) = value.as_object_mut() {
        for key in TEXTS {
            if let Some(Value::String(text)) = record.get_mut(key) {
                *text = paths.text(text)?;
            }
        }
    }
    Ok(())
}

fn hash_of(value: &Value) -> String {
    sha256_24(canonical_json(value).replace("\\\\", "/").as_bytes())
}

fn definition_hash(record: &Value, names: &[&str], data_dir: &str) -> Result<String, Unsupported> {
    let mut picked = Value::Object(pick(record, names));
    rebased(&mut picked, data_dir, SHARED_ROOT)?;
    Ok(hash_of(&picked))
}

fn text(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_owned()
}

/// One item of a move's summary, with the bots that have to go for it to go.
pub struct Listed {
    pub bots: Vec<String>,
    pub routine: bool,
    pub item: Value,
}

/// `name.slice(0, 200)`, in UTF-16 units; a cut inside a surrogate pair cannot be written as Node writes it.
fn label(name: &str) -> Option<&str> {
    let mut units = 0;
    for (at, c) in name.char_indices() {
        if units == 200 {
            return Some(&name[..at]);
        }
        units += c.len_utf16();
        if units > 200 {
            return None;
        }
    }
    Some(name)
}

fn item(kind: &str, record: &Value, parts: Value) -> Result<Value, Unsupported> {
    let id = text(record, "id");
    let name = text(record, "name");
    let label = label(&name).ok_or(Unsupported)?;
    Ok(
        json!({"key": format!("{kind}:{id}"), "kind": kind, "label": label, "id": id, "bot": record["botId"], "parts": parts}),
    )
}

/// The finished runs of a routine that go with it, as `listRuns` orders them: newest scheduled first.
pub fn finished_runs(runs: &[Value], routine: &Value) -> Vec<Value> {
    let mut finished: Vec<Value> = runs
        .iter()
        .filter(|run| run["routineId"] == *routine && carried(run))
        .cloned()
        .collect();
    let at = |run: &Value| run["scheduledFor"].as_f64().unwrap_or_default();
    finished.sort_by(|a, b| at(b).total_cmp(&at(a)));
    finished
}

/// A run that ended and was not started by a webhook.
pub fn carried(run: &Value) -> bool {
    run["status"]
        .as_str()
        .is_some_and(|status| FINISHED.contains(&status))
        && run["triggerSource"] != "webhook"
}

/// The runs a body brings for a routine, as `adoptRoutine` takes them: the schema's own names first, the folder as this
/// server names it.
pub fn arriving_runs(
    sent: Option<&Value>,
    routine: &str,
    from: &str,
    to: &str,
) -> Result<Vec<Value>, Unsupported> {
    const SCHEMA: [&str; 6] = [
        "id",
        "routineId",
        "status",
        "botId",
        "scheduledFor",
        "createdAt",
    ];
    let mut arriving = Vec::new();
    for run in sent.and_then(Value::as_array).into_iter().flatten() {
        let fits = run["id"]
            .as_str()
            .is_some_and(|id| (1..=200).contains(&id.encode_utf16().count()))
            && run["routineId"] == routine
            && run["status"]
                .as_str()
                .is_some_and(|status| FINISHED.contains(&status))
            && run["botId"].is_string()
            && run["scheduledFor"].is_number()
            && run["createdAt"].is_number();
        let Some(fields) = run.as_object().filter(|_| fits) else {
            continue;
        };
        let mut row = pick(run, &SCHEMA);
        row.extend(fields.clone());
        let mut row = Value::Object(row);
        rebased(&mut row, from, to)?;
        arriving.push(row);
    }
    Ok(arriving)
}

pub fn routine_item(
    routine: &Value,
    data_dir: &str,
    runs: &[Value],
) -> Result<Listed, Unsupported> {
    let def = definition_hash(routine, &ROUTINE_FIELDS, data_dir)?;
    let mut ids: Vec<String> = finished_runs(runs, &routine["id"])
        .iter()
        .map(|run| text(run, "id"))
        .collect();
    ids.sort();
    let parts = json!({"def": def, "runs": hash_of(&json!(ids))});
    Ok(Listed {
        bots: vec![text(routine, "botId")],
        routine: true,
        item: item("routine", routine, parts)?,
    })
}

pub fn webhook_item(webhook: &Value, data_dir: &str) -> Result<Listed, Unsupported> {
    let def = definition_hash(webhook, &WEBHOOK_FIELDS, data_dir)?;
    Ok(Listed {
        bots: vec![text(webhook, "botId")],
        routine: false,
        item: item("webhook", webhook, json!({ "def": def }))?,
    })
}

/// Each routine and webhook and whether it is on, as `automationSwitches`; `bot`: that bot's routines only.
pub fn switches(routines: &[Value], webhooks: &[Value], bot: Option<&str>) -> Vec<Value> {
    let one = |kind: &str, record: &Value| {
        let mut switch = Map::new();
        switch.insert(
            "key".into(),
            format!("{kind}:{}", text(record, "id")).into(),
        );
        if let Some(on) = record.get("enabled") {
            switch.insert("on".into(), on.clone());
        }
        Value::Object(switch)
    };
    match bot {
        Some(bot) => routines
            .iter()
            .filter(|routine| routine["botId"] == bot && routine["target"] == "bot")
            .map(|routine| one("routine", routine))
            .collect(),
        None => routines
            .iter()
            .map(|routine| one("routine", routine))
            .chain(webhooks.iter().map(|hook| one("webhook", hook)))
            .collect(),
    }
}

/// The record a key reads, as `kindRecord`: a routine with its switch, the finished runs and when it changed.
pub fn routine_record(routine: &Value, runs: &[Value]) -> Value {
    let mut record = Map::new();
    record.insert("id".into(), routine["id"].clone());
    record.extend(pick(routine, &ROUTINE_FIELDS));
    if let Some(on) = routine.get("enabled") {
        record.insert("enabled".into(), on.clone());
    }
    let mut answer = Map::new();
    answer.insert("record".into(), Value::Object(record));
    answer.insert("runs".into(), finished_runs(runs, &routine["id"]).into());
    if let Some(at) = routine.get("updatedAt") {
        answer.insert("changedAt".into(), at.clone());
    }
    Value::Object(answer)
}

fn units(value: &Value) -> usize {
    value
        .as_str()
        .map_or(usize::MAX, |text| text.encode_utf16().count())
}

fn word_id(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn finite(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_number)
}

/// `routineSchema` of Node: the record of a routine as a computer holds it. Names that are not in it pass through.
pub fn routine_schema(raw: &Value) -> bool {
    let Some(record) = raw.as_object() else {
        return false;
    };
    let text_within = |key: &str, least: usize, most: usize| {
        record
            .get(key)
            .is_some_and(|value| (least..=most).contains(&units(value)))
    };
    let optional = |key: &str, check: &dyn Fn(&Value) -> bool| record.get(key).is_none_or(check);
    record
        .get("id")
        .and_then(Value::as_str)
        .is_some_and(word_id)
        && text_within("name", 0, 200)
        && text_within("prompt", 0, 100_000)
        && ["bot", "room-goal", "room-message"]
            .iter()
            .any(|target| record.get("target") == Some(&json!(target)))
        && text_within("botId", 1, 128)
        && optional("botIds", &|ids| {
            ids.as_array().is_some_and(|ids| {
                ids.len() <= 10 && ids.iter().all(|id| (1..=128).contains(&units(id)))
            })
        })
        && optional("groupId", &|id| units(id) <= 128)
        && ["maus", "cloud"]
            .iter()
            .any(|place| record.get("runOn") == Some(&json!(place)))
        && record.get("schedule").is_some_and(Value::is_object)
        && finite(record.get("durationMinutes"))
        && finite(record.get("createdAt"))
}

/// A routine as it arrives, before it is put beside what is held: its own fields, the folder as this server names it, the
/// phone line as one clipped line. `None` where a field would need the checks, access or delivery of Node's routines, which
/// this server does not hold.
pub fn routine_arrival(
    raw: &Value,
    from: &str,
    to: &str,
) -> Result<Option<Map<String, Value>>, Unsupported> {
    let mut row = Value::Object(Map::new());
    row["id"] = raw["id"].clone();
    for (name, value) in pick(raw, &ROUTINE_FIELDS) {
        row[name.as_str()] = value;
    }
    if ["checks", "access", "deliver"]
        .iter()
        .any(|name| row.get(*name).is_some())
    {
        return Ok(None);
    }
    rebased(&mut row, from, to)?;
    let line = crate::routines::input::push_line(row.get("pushLine"));
    let record = row.as_object_mut().expect("a record");
    match line {
        Some(line) => record.insert("pushLine".into(), line.into()),
        None => record.shift_remove("pushLine"),
    };
    Ok(row.as_object().cloned())
}

/// What is true of a webhook record that this server keeps as Node does: the text fields are text, the lists lists.
pub fn webhook_readable(record: &Value) -> bool {
    let strings = |key: &str| record.get(key).is_some_and(Value::is_string);
    let optional_text = |key: &str| {
        record
            .get(key)
            .is_none_or(|value| value.is_null() || value.is_string())
    };
    let list = record.get("eventTypes").is_none_or(|list| {
        list.is_null()
            || list
                .as_array()
                .is_some_and(|list| list.iter().all(Value::is_string))
    });
    let filter = record
        .get("payloadFilter")
        .is_none_or(|filter| filter.is_null() || filter.is_object());
    strings("name")
        && strings("prompt")
        && strings("botId")
        && optional_text("runOn")
        && optional_text("groupId")
        && list
        && filter
}

#[cfg(test)]
mod tests {
    use super::*;

    fn routine() -> Value {
        json!({"id": "r1", "name": "Morning", "prompt": "Say hi", "target": "bot", "botId": "b1", "runOn": "maus",
            "schedule": {"type": "daily", "time": "09:00"}, "durationMinutes": 30, "createdAt": 5, "enabled": true, "updatedAt": 9})
    }

    #[test]
    fn a_routine_is_listed_under_its_bot_with_a_definition_hash_that_ignores_its_switch() {
        let on = routine_item(&routine(), "/data", &[]).unwrap();
        let mut off = routine();
        off["enabled"] = json!(false);
        off["updatedAt"] = json!(10);
        let off = routine_item(&off, "/data", &[]).unwrap();
        assert_eq!(on.item["key"], "routine:r1");
        assert_eq!(on.item["parts"], off.item["parts"]);
        assert_eq!(on.bots, ["b1"]);
        assert_eq!(on.item["parts"]["runs"], hash_of(&json!([])));
    }

    #[test]
    fn the_data_folder_named_in_a_prompt_is_the_shared_one_when_hashed() {
        let mut here = routine();
        here["prompt"] = json!("Read /data/notes/a.txt, then /data.");
        let mut there = routine();
        there["prompt"] = json!("Read /omb-data/notes/a.txt, then /omb-data.");
        assert_eq!(
            routine_item(&here, "/data", &[]).unwrap().item["parts"],
            routine_item(&there, "/elsewhere", &[]).unwrap().item["parts"]
        );
    }

    #[test]
    fn only_the_finished_runs_of_the_routine_go_and_come() {
        let run = |id: &str, routine: &str, status: &str, at: u32| {
            json!({"extra": 1, "id": id, "routineId": routine, "status": status, "botId": "b1",
                "scheduledFor": at, "createdAt": 1})
        };
        let mut hooked = run("w", "r1", "completed", 9);
        hooked["triggerSource"] = json!("webhook");
        let runs = [
            run("a", "r1", "completed", 1),
            run("b", "r1", "queued", 2),
            run("c", "r2", "failed", 3),
            run("d", "r1", "missed", 4),
            hooked,
        ];
        let ids: Vec<String> = finished_runs(&runs, &json!("r1"))
            .iter()
            .map(|run| text(run, "id"))
            .collect();
        assert_eq!(ids, ["d", "a"]);
        let came = arriving_runs(Some(&json!(runs)), "r1", "/a", "/b").unwrap();
        assert_eq!(came.len(), 3);
        assert_eq!(came[0].as_object().unwrap().keys().next().unwrap(), "id");
    }

    #[test]
    fn a_routine_that_is_not_the_schema_is_refused() {
        assert!(routine_schema(&routine()));
        for (key, value) in [
            ("id", json!("a b")),
            ("name", json!(5)),
            ("target", json!("room")),
            ("botId", json!("")),
            ("runOn", json!("here")),
            ("schedule", json!([])),
            ("durationMinutes", json!("30")),
            ("botIds", json!(null)),
        ] {
            let mut bad = routine();
            bad[key] = value;
            assert!(!routine_schema(&bad), "{key}");
        }
        let mut missing = routine();
        missing.as_object_mut().unwrap().remove("createdAt");
        assert!(!routine_schema(&missing));
    }

    #[test]
    fn an_arriving_routine_keeps_its_own_fields_and_clips_its_phone_line() {
        let mut raw = routine();
        raw["pushLine"] = json!("  Done\u{7}now  ");
        raw["enabled"] = json!(true);
        raw["other"] = json!(1);
        let row = routine_arrival(&raw, "/a", "/b").unwrap().unwrap();
        assert_eq!(row["pushLine"], "Done now");
        assert!(row.get("enabled").is_none() && row.get("other").is_none());
        assert_eq!(row.keys().next().unwrap(), "id");
        raw["checks"] = json!([]);
        assert!(routine_arrival(&raw, "/a", "/b").unwrap().is_none());
    }

    #[test]
    fn switches_list_every_automation_or_one_bots_routines() {
        let hook = json!({"id": "h1", "botId": "b2", "enabled": false});
        let all = switches(&[routine()], &[hook.clone()], None);
        assert_eq!(
            all,
            [
                json!({"key": "routine:r1", "on": true}),
                json!({"key": "webhook:h1", "on": false})
            ]
        );
        assert_eq!(
            switches(&[routine()], &[hook], Some("b2")),
            Vec::<Value>::new()
        );
    }
}
