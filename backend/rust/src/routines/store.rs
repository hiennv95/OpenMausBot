//! `routines.json`, its occurrence ledger and the owner's routine records, read and written as pinned Node does for the
//! routines this backend keeps. The caller does the file work; these functions take and give the files' text.

use super::input::{Platform, host_warning, push_line, sanitize};
use super::object::JsObject;
use super::schedule::{Refused, clean_schedule, initial_occurrence, merge_schedule_update};
use super::{js_json_number, safe_integer};
use jiff::tz::TimeZone;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

mod runs;
pub use runs::WebhookRun;

pub const ROUTINES_FILE: &str = "routines.json";
pub const EVENTS_FILE: &str = "routines-events.json";
pub const LEDGER_FILE: &str = "routines.ledger.jsonl";
pub const LEDGER_MARK: &str = "routines.ledger.mark";
pub const OWNERS_FILE: &str = "owner-routines.json";
const WAKE_HORIZON_MS: f64 = 60.0 * 60_000.0;

const TOP_KEYS: [&str; 9] = [
    "version",
    "frozenResultsCleared",
    "routines",
    "runs",
    "routineRequestReceipts",
    "webhookRunReceipts",
    "startupLaunchId",
    "noStartOffsChecked",
    "oneConversationDefaulted",
];
const ROUTINE_KEYS: [&str; 19] = [
    "id",
    "name",
    "prompt",
    "target",
    "botId",
    "runOn",
    "enabled",
    "schedule",
    "durationMinutes",
    "timeoutMinutes",
    "attachments",
    "continuity",
    "sameConversation",
    "overlap",
    "runOnStartup",
    "pushLine",
    "nextRunAt",
    "createdAt",
    "updatedAt",
];

fn unsupported(what: &'static str) -> Refused {
    Refused::Unsupported(what)
}

fn error(message: &str) -> Refused {
    Refused::Status(500, message.to_owned())
}

/// The routines as pinned Node holds them after reading `routines.json` at start.
#[derive(Clone, Debug)]
pub struct Routines {
    pub routines: Vec<JsObject>,
    /// The runs, newest last, as the file keeps them.
    pub runs: Vec<Value>,
    receipts: Vec<Value>,
    startup_launch_id: Option<Value>,
    /// The file was there at start, so Node's one look for routines it once switched off was taken.
    no_start_offs_checked: bool,
}

fn load_routine(saved: &Value, now: f64) -> Result<JsObject, Refused> {
    let Some(map) = saved.as_object() else {
        return Err(unsupported("a routine row that is not an object"));
    };
    if map.keys().any(|key| !ROUTINE_KEYS.contains(&key.as_str())) {
        return Err(unsupported(
            "routines with fields this backend does not keep",
        ));
    }
    if map.get("target").is_some_and(|target| target != "bot")
        || map.get("runOn").is_some_and(|run_on| run_on != "maus")
    {
        return Err(unsupported("room or cloud routines"));
    }
    if map
        .get("attachments")
        .is_some_and(|items| items.as_array().is_none_or(|items| !items.is_empty()))
    {
        return Err(unsupported("attachments"));
    }
    if !map.get("id").is_some_and(Value::is_string)
        || !map.get("botId").is_some_and(Value::is_string)
    {
        return Err(unsupported("a routine without an id or a bot"));
    }
    let schedule = match clean_schedule(map.get("schedule").unwrap_or(&Value::Null), now) {
        Ok(schedule)
            if matches!(
                schedule["type"].as_str(),
                Some("once" | "daily" | "interval")
            ) =>
        {
            schedule
        }
        _ => return Err(unsupported("schedules this backend does not keep")),
    };
    let mut loaded = JsObject::from_map(map);
    let timeout = map.get("timeoutMinutes").filter(|minutes| {
        minutes
            .as_f64()
            .is_some_and(|n| n.fract() == 0.0 && (5.0..=1_440.0).contains(&n))
    });
    let fields: [(&str, Option<Value>); 26] = [
        ("schedule", Some(schedule)),
        ("target", Some("bot".into())),
        ("botIds", None),
        ("groupId", None),
        (
            "runOn",
            Some(map.get("runOn").cloned().unwrap_or_else(|| "maus".into())),
        ),
        ("useLentComputer", None),
        ("timeoutMinutes", timeout.cloned()),
        ("attachments", Some(json!([]))),
        ("sourceThreadId", None),
        ("resultsThreadId", None),
        ("lastReportedThreadId", None),
        (
            "overlap",
            (map.get("overlap") == Some(&Value::from("queue"))).then(|| "queue".into()),
        ),
        (
            "runOnStartup",
            (map.get("runOnStartup") == Some(&Value::Bool(true))).then_some(Value::Bool(true)),
        ),
        ("pushLine", push_line(map.get("pushLine")).map(Value::from)),
        ("modelSelection", None),
        ("skippedRuns", None),
        ("lastSkippedAt", None),
        ("installedPackage", None),
        ("checkedAt", None),
        ("checkTrouble", None),
        ("checkTroubleCode", None),
        ("wakeAt", None),
        ("heldFor", None),
        ("computer", None),
        ("script", None),
        ("scriptRun", None),
    ];
    for (key, value) in fields {
        loaded.set(key, value);
    }
    for key in [
        "botIds",
        "timeoutMinutes",
        "runOnStartup",
        "pushLine",
        "modelSelection",
        "installedPackage",
        "checkedAt",
        "checkTrouble",
        "checkTroubleCode",
        "wakeAt",
        "heldFor",
        "computer",
        "useLentComputer",
        "script",
        "scriptRun",
    ] {
        if loaded.get(key).is_none() {
            loaded.delete(key);
        }
    }
    Ok(loaded)
}

/// What the file says when the server starts; `None` when it is not there.
pub fn load(text: Option<&str>, now: f64) -> Result<Routines, Refused> {
    let Some(text) = text else {
        return Ok(Routines {
            routines: Vec::new(),
            runs: Vec::new(),
            receipts: Vec::new(),
            startup_launch_id: None,
            no_start_offs_checked: false,
        });
    };
    let Ok(Value::Object(disk)) = crate::json_input::from_str::<Value>(text) else {
        return Err(unsupported("a routines.json that cannot be read"));
    };
    if disk.keys().any(|key| !TOP_KEYS.contains(&key.as_str())) {
        return Err(unsupported("routine holds and notices"));
    }
    if disk.get("frozenResultsCleared") != Some(&Value::Bool(true))
        || disk.get("oneConversationDefaulted") != Some(&Value::Bool(true))
    {
        return Err(unsupported("a routines.json from an older version"));
    }
    if disk
        .get("routineRequestReceipts")
        .is_some_and(|rows| rows.as_array().is_none_or(|rows| !rows.is_empty()))
    {
        return Err(unsupported("routine request receipts"));
    }
    let runs = runs::load_runs(disk.get("runs"))?;
    let receipts = match disk.get("webhookRunReceipts") {
        None => Vec::new(),
        Some(Value::Array(rows)) => rows.clone(),
        Some(_) => return Err(unsupported("a routines.json that cannot be read")),
    };
    let routines = match disk.get("routines") {
        None => Vec::new(),
        Some(Value::Array(rows)) => rows
            .iter()
            .map(|row| load_routine(row, now))
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(unsupported("a routines.json that cannot be read")),
    };
    Ok(Routines {
        routines,
        runs,
        receipts,
        startup_launch_id: disk
            .get("startupLaunchId")
            .filter(|id| id.is_string())
            .cloned(),
        no_start_offs_checked: true,
    })
}

impl Routines {
    pub fn file_text(&self) -> String {
        let mut file = Map::new();
        file.insert("version".into(), json!(1));
        file.insert("frozenResultsCleared".into(), json!(true));
        file.insert(
            "routines".into(),
            Value::Array(self.routines.iter().map(JsObject::to_value).collect()),
        );
        file.insert("runs".into(), Value::Array(self.runs.clone()));
        file.insert("routineRequestReceipts".into(), json!([]));
        file.insert(
            "webhookRunReceipts".into(),
            Value::Array(self.receipts.clone()),
        );
        if let Some(id) = &self.startup_launch_id {
            file.insert("startupLaunchId".into(), id.clone());
        }
        if self.no_start_offs_checked {
            file.insert("noStartOffsChecked".into(), json!(true));
        }
        file.insert("oneConversationDefaulted".into(), json!(true));
        Value::Object(file).to_string()
    }

    /// The fingerprint the ledger compares between saves.
    pub fn fingerprint(&self) -> String {
        self.routines
            .iter()
            .map(|routine| {
                let text = |key| {
                    routine
                        .get(key)
                        .map_or_else(|| "undefined".to_owned(), super::js_to_string)
                };
                let on = if routine.get("enabled") == Some(&Value::Bool(true)) {
                    1
                } else {
                    0
                };
                format!(
                    "{}:{on}:{}:{}",
                    text("id"),
                    text("nextRunAt"),
                    text("updatedAt")
                )
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    /// `wakeHold`: with no run held, a routine due within the hour keeps the desktop awake.
    pub fn wake_hold(&self, now: f64) -> Value {
        let due = self
            .routines
            .iter()
            .filter(|routine| routine.get("enabled") == Some(&Value::Bool(true)))
            .filter_map(|routine| routine.get("nextRunAt").and_then(Value::as_f64))
            .filter(|at| *at <= now + WAKE_HORIZON_MS)
            .reduce(f64::min);
        match due {
            Some(at) => json!({ "hold": true, "reason": "due", "at": js_json_number(at) }),
            None => json!({ "hold": false }),
        }
    }

    pub fn find(&self, id: &str) -> Option<&JsObject> {
        self.routines
            .iter()
            .find(|routine| routine.get("id") == Some(&Value::from(id)))
    }

    /// A routine as the list gives it, without runs: a copy with its warning.
    pub fn with_health(routine: &JsObject, platform: Platform) -> Value {
        let mut shown = routine.clone();
        shown.delete("installedPackage");
        let prompt = routine.get("prompt").and_then(Value::as_str).unwrap_or("");
        let run_on = routine
            .get("runOn")
            .and_then(Value::as_str)
            .unwrap_or("maus");
        if let Some(warning) = host_warning(prompt, run_on, platform) {
            shown.set("warning", Some(warning.into()));
        }
        shown.to_value()
    }

    /// `RoutineManager.create` for an input this backend keeps. `bot_present` is `botPresent`.
    pub fn create(
        &mut self,
        body: &Value,
        id: String,
        now: f64,
        zone: &TimeZone,
        bot_present: &dyn Fn(&str) -> bool,
    ) -> Result<JsObject, Refused> {
        if body.is_null() {
            return Err(unsupported("a body that is not an object"));
        }
        if body.get("resultsThreadId").is_some() {
            return Err(unsupported("a results conversation"));
        }
        let field = |key: &str| body.as_object().and_then(|map| map.get(key)).cloned();
        let clean = sanitize(&field, now, true)?;
        let bot = clean.get("botId").and_then(Value::as_str).unwrap_or("");
        if !bot_present(bot) {
            return Err(error("The assigned bot no longer exists"));
        }
        let schedule = clean.get("schedule").cloned().unwrap_or(Value::Null);
        let enabled = clean.get("enabled") == Some(&Value::Bool(true));
        let next = if enabled {
            initial_occurrence(&schedule, now, zone)
        } else {
            None
        };
        if schedule["type"] == "interval" && enabled && next.is_none() {
            return Err(error(
                "This interval has no future runs. Choose a later end date or turn it off.",
            ));
        }
        let mut routine = JsObject::default();
        routine.set("id", Some(id.into()));
        routine.assign(&clean);
        routine.set("sourceThreadId", None);
        routine.set("nextRunAt", Some(next.map_or(Value::Null, js_json_number)));
        routine.set("createdAt", Some(js_json_number(now)));
        routine.set("updatedAt", Some(js_json_number(now)));
        self.routines.insert(0, routine.clone());
        Ok(routine)
    }

    /// `RoutineManager.update`; `Ok(None)` for a routine that is not there.
    pub fn update(
        &mut self,
        id: &str,
        patch: &Value,
        now: f64,
        zone: &TimeZone,
        bot_present: &dyn Fn(&str) -> bool,
    ) -> Result<Option<JsObject>, Refused> {
        if !patch.is_object() {
            return Err(unsupported("a body that is not an object"));
        }
        let Some(at) = self
            .routines
            .iter()
            .position(|routine| routine.get("id") == Some(&Value::from(id)))
        else {
            return Ok(None);
        };
        let empty = Map::new();
        let patch = patch.as_object().unwrap_or(&empty);
        if patch.get("resultsThreadId").is_some() {
            return Err(unsupported("a results conversation"));
        }
        let routine = self.routines[at].clone();
        let asked = |key: &str| patch.get(key).filter(|value| !value.is_null()).cloned();
        let either = |key: &str| asked(key).or_else(|| routine.get(key).cloned());
        let own = |key: &str| {
            if patch.contains_key(key) {
                patch.get(key).cloned()
            } else {
                routine.get(key).cloned()
            }
        };
        let schedule = match patch.get("schedule") {
            Some(incoming) if super::object::truthy(Some(incoming)) => Some(merge_schedule_update(
                routine.get("schedule").unwrap_or(&Value::Null),
                incoming,
            )),
            _ => routine.get("schedule").cloned(),
        };
        let bot_ids = if patch.contains_key("botIds") {
            patch.get("botIds").cloned()
        } else {
            None
        };
        let mut input = JsObject::default();
        for key in [
            "name",
            "prompt",
            "target",
            "botId",
            "runOn",
            "enabled",
            "durationMinutes",
            "attachments",
            "continuity",
            "sameConversation",
            "runOnStartup",
        ] {
            input.set(key, either(key));
        }
        for key in [
            "timeoutMinutes",
            "modelSelection",
            "overlap",
            "pushLine",
            "checks",
            "accounts",
            "access",
            "deliver",
            "computer",
            "useLentComputer",
        ] {
            input.set(key, own(key));
        }
        input.set("botIds", bot_ids);
        input.set("schedule", schedule);
        input.set(
            "script",
            if patch.contains_key("script") {
                patch.get("script").cloned()
            } else {
                None
            },
        );
        let field = |key: &str| input.get(key).cloned();
        let clean = sanitize(&field, now, false)?;
        let bot = clean.get("botId").and_then(Value::as_str).unwrap_or("");
        if !bot_present(bot) {
            return Err(error("The assigned bot no longer exists"));
        }
        let new_schedule = clean.get("schedule").cloned().unwrap_or(Value::Null);
        let old_schedule = routine.get("schedule").cloned().unwrap_or(Value::Null);
        if (new_schedule["type"] == "event") != (old_schedule["type"] == "event") {
            return Err(error(
                "Create a separate automation to switch between event and timed schedules",
            ));
        }
        let (new_text, old_text) = (new_schedule.to_string(), old_schedule.to_string());
        let schedule_changed = new_text != old_text;
        let enabled = clean.get("enabled") == Some(&Value::Bool(true));
        let enabled_changed = clean.get("enabled") != routine.get("enabled");
        if enabled_changed
            && enabled
            && new_schedule["type"] == "once"
            && new_schedule["at"].as_f64().is_some_and(|at| at <= now)
        {
            return Err(Refused::Status(
                400,
                "Its time has passed. Edit it to pick a new time.".to_owned(),
            ));
        }
        let next = if !enabled {
            Value::Null
        } else if schedule_changed || enabled_changed {
            initial_occurrence(&new_schedule, now, zone).map_or(Value::Null, js_json_number)
        } else {
            routine.get("nextRunAt").cloned().unwrap_or(Value::Null)
        };
        if new_schedule["type"] == "interval" && enabled && next.is_null() {
            return Err(error(
                "This interval has no future runs. Choose a later end date or turn it off.",
            ));
        }
        let mut changed = routine.clone();
        if routine.get("botId") != clean.get("botId")
            || routine.get("target") != clean.get("target")
        {
            changed.delete("lastReportedThreadId");
        }
        let results = if routine.get("botId") == clean.get("botId") {
            routine.get("resultsThreadId").cloned()
        } else {
            None
        };
        changed.assign(&clean);
        changed.set("resultsThreadId", results);
        changed.set("nextRunAt", Some(next));
        let updated = routine
            .get("updatedAt")
            .and_then(safe_integer)
            .map_or(now, |at| now.max(at + 1.0));
        changed.set("updatedAt", Some(js_json_number(updated)));
        if patch.contains_key("enabled") {
            changed.delete("heldFor");
        }
        for key in [
            "botIds",
            "mentions",
            "continuity",
            "sameConversation",
            "modelSelection",
            "overlap",
            "runOnStartup",
            "pushLine",
            "accounts",
            "access",
            "deliver",
            "computer",
            "useLentComputer",
        ] {
            if !super::object::truthy(clean.get(key)) {
                changed.delete(key);
            }
        }
        for key in [
            "checks",
            "checkedAt",
            "checkTrouble",
            "checkTroubleCode",
            "wakeAt",
            "checks",
            "script",
        ] {
            changed.delete(key);
        }
        if patch.contains_key("timeoutMinutes")
            && patch.get("timeoutMinutes").is_none_or(Value::is_null)
        {
            changed.delete("timeoutMinutes");
        }
        self.routines[at] = changed.clone();
        Ok(Some(changed))
    }

    /// `RoutineManager.adopt` for one routine another server holds: it is off unless it was on here, and keeps the time it
    /// was due. A row this backend would read differently from how it was sent is refused.
    pub fn adopt(&mut self, arriving: &Map<String, Value>, now: f64) -> Result<(), Refused> {
        let at = self
            .routines
            .iter()
            .position(|routine| routine.get("id") == arriving.get("id"));
        let kept = at.map(|at| &self.routines[at]);
        let mut row = arriving.clone();
        row.insert(
            "enabled".into(),
            kept.and_then(|kept| kept.get("enabled"))
                .filter(|on| !on.is_null())
                .cloned()
                .unwrap_or(Value::Bool(false)),
        );
        row.insert(
            "nextRunAt".into(),
            kept.and_then(|kept| kept.get("nextRunAt"))
                .cloned()
                .unwrap_or(Value::Null),
        );
        row.insert("updatedAt".into(), js_json_number(now));
        let row = Value::Object(row);
        let adopted = load_routine(&row, now)?;
        if adopted.to_value() != row {
            return Err(unsupported("a routine this backend would read differently"));
        }
        match at {
            Some(at) => self.routines[at] = adopted,
            None => self.routines.insert(0, adopted),
        }
        Ok(())
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.routines.len();
        self.routines
            .retain(|routine| routine.get("id") != Some(&Value::from(id)));
        self.routines.len() != before
    }
}

const MAX_SEQ: f64 = 1e15;
const COMPACT_SLACK_LINES: usize = 500;

/// What a save writes to the occurrence ledger when no run is held: one counted line, and the mark.
pub struct LedgerWrite {
    pub append: String,
    /// The whole file instead, when it has grown past its records.
    pub rewrite: Option<String>,
    pub mark: String,
}

fn whole_number(value: Option<&Value>, max: f64) -> Option<f64> {
    value
        .and_then(safe_integer)
        .filter(|n| *n >= 0.0 && *n <= max)
}

/// The ledger write for a save whose routines changed (`RoutineLedger.write([], [])`).
pub fn ledger_write(
    ledger: Option<&str>,
    mark: Option<&str>,
    now: f64,
) -> Result<LedgerWrite, Refused> {
    let text = ledger.unwrap_or("");
    let mut sequence = 0.0_f64;
    let mut lines = 0usize;
    let missing = text.trim().is_empty();
    if !missing {
        if !text.ends_with('\n') {
            return Err(unsupported("a damaged run ledger"));
        }
        for line in text.split('\n').filter(|line| !line.is_empty()) {
            lines += 1;
            let entry = crate::json_input::from_str::<Value>(line).ok();
            let Some(seq) = entry
                .as_ref()
                .and_then(|entry| whole_number(entry.get("s"), MAX_SEQ))
            else {
                return Err(unsupported("a damaged run ledger"));
            };
            if entry
                .as_ref()
                .is_some_and(|entry| entry.get("o").is_some() || entry.get("x").is_some())
            {
                return Err(unsupported("a run ledger with occurrences"));
            }
            sequence = sequence.max(seq);
        }
    }
    let mark = mark
        .and_then(|text| crate::json_input::from_str::<Value>(text).ok())
        .and_then(|mark| {
            Some((
                whole_number(mark.get("seq"), MAX_SEQ)?,
                whole_number(mark.get("at"), 1e15)?,
            ))
        });
    if let Some((seq, _)) = mark {
        if !missing && sequence < seq {
            return Err(unsupported("a run ledger brought back from a backup"));
        }
        sequence = MAX_SEQ.min(sequence.max(if missing { seq + 1.0 } else { seq }));
    }
    let sequence = MAX_SEQ.min(sequence + 1.0);
    let append = format!("{}\n", json!({ "s": js_json_number(sequence) }));
    let rewrite = (lines + 1 > COMPACT_SLACK_LINES)
        .then(|| format!("{}\n", json!({ "v": 1, "s": js_json_number(sequence) })));
    let mark =
        json!({ "v": 1, "seq": js_json_number(sequence), "at": js_json_number(now) }).to_string();
    Ok(LedgerWrite {
        append,
        rewrite,
        mark,
    })
}

/// `routineFingerprint`: what the owner's record of a routine is compared against.
pub fn owner_fingerprint(routine: &JsObject) -> String {
    let or = |key: &str, fallback: Value| routine.get(key).cloned().unwrap_or(fallback);
    let shape = json!([
        or("prompt", "".into()),
        or("target", Value::Null),
        or("botId", "".into()),
        or("groupId", Value::Null),
        [],
        or("schedule", Value::Null),
        or("runOn", Value::Null),
    ]);
    Sha256::digest(shape.to_string().as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `owner-routines.json` as `createCloudRoutineAuthors` reads it: a damaged file is none.
pub struct Owners {
    routines: Map<String, Value>,
    writers: Map<String, Value>,
}

fn short_key(key: &str) -> bool {
    key.encode_utf16().count() <= 128
}

impl Owners {
    /// `text` is None when the file is missing, a link, or larger than 1 MB.
    pub fn read(text: Option<&str>) -> Self {
        let empty = Self {
            routines: Map::new(),
            writers: Map::new(),
        };
        let Some(Ok(Value::Object(file))) = text.map(crate::json_input::from_str::<Value>) else {
            return empty;
        };
        if file
            .keys()
            .any(|key| !["version", "routines", "writers"].contains(&key.as_str()))
            || file.get("version") != Some(&json!(1))
        {
            return empty;
        }
        let hash = |value: &Value| {
            value.as_str().is_some_and(|text| {
                text.len() == 64
                    && text
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
        };
        let person = |value: &Value| {
            value.as_str().is_some_and(|text| {
                text.strip_prefix("p_").is_some_and(|rest| {
                    rest.len() == 22
                        && rest
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                })
            })
        };
        let Some(Value::Object(routines)) = file.get("routines") else {
            return empty;
        };
        if !routines
            .iter()
            .all(|(key, value)| short_key(key) && hash(value))
        {
            return empty;
        }
        let writers = match file.get("writers") {
            None => Map::new(),
            Some(Value::Object(writers))
                if writers
                    .iter()
                    .all(|(key, value)| short_key(key) && person(value)) =>
            {
                writers.clone()
            }
            Some(_) => return empty,
        };
        Self {
            routines: routines.clone(),
            writers,
        }
    }

    pub fn text(&self) -> String {
        json!({ "version": 1, "routines": self.routines, "writers": self.writers }).to_string()
    }

    pub fn authored(&self, id: &str, routine: &JsObject) -> bool {
        self.routines.get(id).and_then(Value::as_str) == Some(owner_fingerprint(routine).as_str())
    }

    pub fn record(&mut self, id: &str, routine: &JsObject) {
        self.routines
            .insert(id.to_owned(), owner_fingerprint(routine).into());
    }

    /// Someone other than the owner changed the routine: it is no longer the owner's. True when the file changes.
    pub fn forget(&mut self, id: &str) -> bool {
        self.routines.shift_remove(id).is_some()
    }

    /// True when the file changes.
    pub fn remove(&mut self, id: &str) -> bool {
        let known = self.routines.contains_key(id) || self.writers.contains_key(id);
        self.routines.shift_remove(id);
        self.writers.shift_remove(id);
        known
    }
}

#[cfg(test)]
mod tests;
