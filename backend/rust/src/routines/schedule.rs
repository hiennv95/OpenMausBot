//! A routine's schedule: parsed from input, and when it next runs, read in this computer's local time as pinned Node
//! reads it (`Date`'s local methods: a clock time a spring-forward gap skips runs after the gap, a repeated one at its
//! first occurrence).

use super::{js_json_number, js_to_number, js_to_string, safe_integer};
use jiff::civil::{Date, DateTime};
use jiff::tz::{Disambiguation, TimeZone};
use jiff::{Timestamp, ToSpan};
use serde_json::{Map, Value, json};

pub const MAX_DATE_MS: f64 = 8_640_000_000_000_000.0;
const LOCAL_DAY_MS: f64 = 24.0 * 60.0 * 60_000.0;
/// A weekly window can disappear entirely in a spring-forward gap: search past that skipped week.
const INTERVAL_RESTRICTION_SEARCH_MS: f64 = 16.0 * LOCAL_DAY_MS;
pub const ALL_DAYS: [i64; 7] = [0, 1, 2, 3, 4, 5, 6];

/// Why a schedule was not taken: Node's sentence with its status, or a kind this backend does not run yet.
#[derive(Debug, PartialEq)]
pub enum Refused {
    Status(u16, String),
    Unsupported(&'static str),
}

fn bad(message: &str) -> Refused {
    Refused::Status(400, message.to_owned())
}

pub fn clock_minutes(value: &str) -> Option<i64> {
    let bytes = value.as_bytes();
    if bytes.len() != 5
        || bytes[2] != b':'
        || !bytes
            .iter()
            .enumerate()
            .all(|(at, b)| at == 2 || b.is_ascii_digit())
    {
        return None;
    }
    let hour = i64::from(bytes[0] - b'0') * 10 + i64::from(bytes[1] - b'0');
    let minute = i64::from(bytes[3] - b'0') * 10 + i64::from(bytes[4] - b'0');
    (hour <= 23 && minute <= 59).then_some(hour * 60 + minute)
}

/// `cleanDays`: the whole numbers 0 to 6 asked for, sorted as strings sort them (all one digit), or every day.
pub fn clean_days(days: &Value) -> Vec<i64> {
    let Some(days) = days.as_array() else {
        return ALL_DAYS.to_vec();
    };
    let mut out: Vec<i64> = Vec::new();
    for day in days {
        if let Some(day) = safe_integer(day).filter(|d| (0.0..=6.0).contains(d)) {
            let day = day as i64;
            if !out.contains(&day) {
                out.push(day);
            }
        }
    }
    out.sort_unstable();
    if out.is_empty() {
        ALL_DAYS.to_vec()
    } else {
        out
    }
}

fn interval_weekdays(value: Option<&Value>) -> Result<Option<Vec<i64>>, Refused> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let days = value
        .as_array()
        .filter(|days| !days.is_empty() && days.len() <= ALL_DAYS.len());
    let Some(days) = days else {
        return Err(bad("Choose at least one valid interval day"));
    };
    let mut out = Vec::new();
    for day in days {
        match safe_integer(day).filter(|d| day.is_number() && (0.0..=6.0).contains(d)) {
            Some(day) => out.push(day as i64),
            None => return Err(bad("Interval days must be whole numbers from 0 to 6")),
        }
    }
    let mut unique = out.clone();
    unique.sort_unstable();
    unique.dedup();
    if unique.len() != out.len() {
        return Err(bad("Choose each interval day only once"));
    }
    Ok((unique.len() != ALL_DAYS.len()).then_some(unique))
}

fn interval_window(value: Option<&Value>, every_minutes: f64) -> Result<Option<Value>, Refused> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let Some(window) = value.as_object() else {
        return Err(bad("Choose a valid interval time window"));
    };
    let text = |key| {
        window
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let (start, end) = (text("start"), text("end"));
    let (Some(from), Some(to)) = (clock_minutes(&start), clock_minutes(&end)) else {
        return Err(bad("Interval window times must use HH:MM"));
    };
    if from >= to {
        return Err(bad(
            "Interval window must start before it ends on the same day",
        ));
    }
    if ((to - from) as f64) < every_minutes {
        return Err(bad(
            "Interval window must be at least as long as the interval",
        ));
    }
    Ok(Some(json!({ "start": start, "end": end })))
}

fn is_engine_id(engine: &str) -> bool {
    (1..=128).contains(&engine.encode_utf16().count())
        && engine
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
}

/// `cleanSchedule`: every refusal is a 400 (`RoutineScheduleError`).
pub fn clean_schedule(schedule: &Value, _after: f64) -> Result<Value, Refused> {
    let kind = schedule.get("type").filter(|_| schedule.is_object());
    let field = |key: &str| schedule.get(key);
    match kind.and_then(Value::as_str) {
        Some("event") => {
            if schedule
                .as_object()
                .is_some_and(|object| object.keys().any(|key| key != "type"))
            {
                return Err(bad("Event schedules accept only type"));
            }
            Ok(json!({ "type": "event" }))
        }
        Some("cron") => Err(Refused::Unsupported("cron schedules")),
        Some("limit_reset") => {
            let engine = field("engine")
                .and_then(Value::as_str)
                .map(crate::js_data::trim)
                .unwrap_or("");
            if !is_engine_id(engine) {
                return Err(bad("Choose which AI's limit to wait for"));
            }
            let repeat = field("repeat");
            if repeat.is_some_and(|r| r != "once" && r != "every_reset") {
                return Err(bad("Choose once or every reset"));
            }
            let at = field("at")
                .and_then(safe_integer)
                .filter(|at| *at > 0.0 && *at <= MAX_DATE_MS)
                .map_or(Value::Null, js_json_number);
            Ok(
                json!({ "type": "limit_reset", "engine": engine, "repeat": repeat.cloned().unwrap_or("once".into()), "at": at }),
            )
        }
        Some("once") => {
            let at = field("at").map_or(f64::NAN, js_to_number);
            if !at.is_finite() || at.abs() > MAX_DATE_MS {
                return Err(bad("Choose a valid date and time"));
            }
            Ok(json!({ "type": "once", "at": js_json_number(at) }))
        }
        Some("daily") => {
            let time = match field("time") {
                None | Some(Value::Null) => String::new(),
                Some(time) => js_to_string(time),
            };
            if clock_minutes(&time).is_none() {
                return Err(bad("Time must use HH:MM"));
            }
            Ok(
                json!({ "type": "daily", "time": time, "weekdays": clean_days(field("weekdays").unwrap_or(&Value::Null)) }),
            )
        }
        Some("interval") => {
            let every = field("everyMinutes")
                .and_then(safe_integer)
                .filter(|every| (5.0..=1_440.0).contains(every));
            let Some(every) = every else {
                return Err(bad(
                    "Interval must be a whole number from 5 to 1440 minutes",
                ));
            };
            let anchor = field("anchorAt")
                .and_then(safe_integer)
                .filter(|anchor| *anchor >= 0.0 && *anchor <= MAX_DATE_MS);
            let Some(anchor) = anchor else {
                return Err(bad("Choose a valid interval start time"));
            };
            let weekdays = interval_weekdays(field("weekdays"))?;
            let window = interval_window(field("window"), every)?;
            let ends_at = match field("endsAt").filter(|v| !v.is_null()) {
                None => None,
                Some(value) => Some(
                    safe_integer(value)
                        .filter(|ends| *ends >= anchor && *ends <= MAX_DATE_MS)
                        .ok_or_else(|| bad("Choose a valid interval end time after its start"))?,
                ),
            };
            let mut out = Map::new();
            out.insert("type".into(), "interval".into());
            out.insert("everyMinutes".into(), js_json_number(every));
            out.insert("anchorAt".into(), js_json_number(anchor));
            if let Some(weekdays) = weekdays {
                out.insert("weekdays".into(), json!(weekdays));
            }
            if let Some(window) = window {
                out.insert("window".into(), window);
            }
            if let Some(ends) = ends_at {
                out.insert("endsAt".into(), js_json_number(ends));
            }
            Ok(Value::Object(out))
        }
        _ => Err(bad("Choose a supported schedule")),
    }
}

/// `mergeScheduleUpdate`: an interval edit keeps the days, window and end it does not name.
pub fn merge_schedule_update(current: &Value, incoming: &Value) -> Value {
    if current["type"] != "interval" || incoming.get("type") != Some(&Value::from("interval")) {
        return incoming.clone();
    }
    let mut merged = incoming.as_object().cloned().unwrap_or_default();
    for key in ["weekdays", "window", "endsAt"] {
        if !merged.contains_key(key) && current.get(key).is_some_and(|v| !v.is_null()) {
            merged.insert(key.into(), current[key].clone());
        }
    }
    Value::Object(merged)
}

fn local(at: f64, zone: &TimeZone) -> Option<DateTime> {
    Timestamp::from_millisecond(at as i64)
        .ok()
        .map(|stamp| zone.to_datetime(stamp))
}

fn weekday_of(at: f64, zone: &TimeZone) -> Option<i64> {
    local(at, zone).map(|time| i64::from(time.weekday().to_sunday_zero_offset()))
}

fn number(schedule: &Value, key: &str) -> Option<f64> {
    schedule.get(key).and_then(Value::as_f64)
}

fn has_restrictions(schedule: &Value) -> bool {
    ["weekdays", "window", "endsAt"]
        .iter()
        .any(|key| schedule.get(*key).is_some_and(|v| !v.is_null()))
}

fn interval_allows(schedule: &Value, at: f64, zone: &TimeZone) -> bool {
    if number(schedule, "endsAt").is_some_and(|ends| at > ends) {
        return false;
    }
    let Some(time) = local(at, zone) else {
        return false;
    };
    if let Some(days) = schedule.get("weekdays").and_then(Value::as_array) {
        let day = i64::from(time.weekday().to_sunday_zero_offset());
        if !days.iter().any(|d| d.as_i64() == Some(day)) {
            return false;
        }
    }
    if let Some(window) = schedule.get("window").filter(|w| w.is_object()) {
        let minute = i64::from(time.hour()) * 60 + i64::from(time.minute());
        let start = window["start"]
            .as_str()
            .and_then(clock_minutes)
            .unwrap_or(0);
        let end = window["end"].as_str().and_then(clock_minutes).unwrap_or(0);
        if minute < start || minute >= end {
            return false;
        }
    }
    true
}

fn next_aligned_interval(schedule: &Value, after: f64) -> Option<f64> {
    let anchor = number(schedule, "anchorAt")?;
    if anchor > after {
        return Some(anchor);
    }
    let interval = number(schedule, "everyMinutes")? * 60_000.0;
    let elapsed = ((after - anchor) / interval).floor();
    let candidate = anchor + (elapsed + 1.0) * interval;
    (candidate.fract() == 0.0
        && candidate.abs() <= 9_007_199_254_740_991.0
        && candidate <= MAX_DATE_MS)
        .then_some(candidate)
}

/// `latestIntervalOccurrence`: the newest occurrence at or before `at`.
pub fn latest_interval_occurrence(schedule: &Value, at: f64, zone: &TimeZone) -> Option<f64> {
    let interval = number(schedule, "everyMinutes")? * 60_000.0;
    let anchor = number(schedule, "anchorAt")?;
    let ceiling = at.min(number(schedule, "endsAt").unwrap_or(at));
    if anchor > ceiling {
        return None;
    }
    let mut candidate = anchor + ((ceiling - anchor) / interval).floor() * interval;
    if !has_restrictions(schedule) {
        return Some(candidate);
    }
    let most = (INTERVAL_RESTRICTION_SEARCH_MS / interval).ceil() as usize + 2;
    for _ in 0..most {
        if interval_allows(schedule, candidate, zone) {
            return Some(candidate);
        }
        let previous = candidate - interval;
        if previous < anchor {
            return None;
        }
        candidate = previous;
    }
    None
}

/// `new Date(after)` moved `offset` local days, then set to `hour:minute` local time.
fn local_day_at(after: f64, offset: i64, hour: i8, minute: i8, zone: &TimeZone) -> Option<f64> {
    let day: Date = local(after, zone)?.date().checked_add(offset.days()).ok()?;
    let time = day.at(hour, minute, 0, 0);
    let stamp = zone
        .to_ambiguous_timestamp(time)
        .disambiguate(Disambiguation::Compatible)
        .ok()?;
    Some(stamp.as_millisecond() as f64)
}

pub fn next_occurrence(schedule: &Value, after: f64, zone: &TimeZone) -> Option<f64> {
    match schedule["type"].as_str()? {
        "event" | "cron" => None,
        "once" => number(schedule, "at").filter(|at| *at > after),
        "limit_reset" => number(schedule, "at").filter(|at| *at > after),
        "interval" => {
            let interval = number(schedule, "everyMinutes")? * 60_000.0;
            let mut candidate = next_aligned_interval(schedule, after);
            if !has_restrictions(schedule) {
                return candidate;
            }
            let most = (INTERVAL_RESTRICTION_SEARCH_MS / interval).ceil() as usize + 2;
            for _ in 0..most {
                let at = candidate?;
                if number(schedule, "endsAt").is_some_and(|ends| at > ends) {
                    return None;
                }
                if interval_allows(schedule, at, zone) {
                    return Some(at);
                }
                let next = at + interval;
                candidate = (next <= MAX_DATE_MS).then_some(next);
            }
            None
        }
        _ => {
            let minutes = clock_minutes(schedule["time"].as_str()?)?;
            let days = clean_days(&schedule["weekdays"]);
            (0..=8).find_map(|offset| {
                let at = local_day_at(
                    after,
                    offset,
                    (minutes / 60) as i8,
                    (minutes % 60) as i8,
                    zone,
                )?;
                (at > after && days.contains(&weekday_of(at, zone)?)).then_some(at)
            })
        }
    }
}

/// `initialOccurrence`: a one-time or limit-reset routine keeps its own time, past or not.
pub fn initial_occurrence(schedule: &Value, now: f64, zone: &TimeZone) -> Option<f64> {
    match schedule["type"].as_str() {
        Some("once" | "limit_reset") => number(schedule, "at"),
        _ => next_occurrence(schedule, now, zone),
    }
}
