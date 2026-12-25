//! The only files Sentinel writes, both owner-only; issues hold ids into the data dir, never tool output or message text.

use super::detect::Observation;
use serde_json::{Map, Value};
use std::fs;
use std::io::{self, Write};
use std::path::Path;

pub const ISSUES_FILE: &str = "issues.jsonl";
pub const STATE_FILE: &str = "state.json";
/// Another version's state is dropped and the next scan starts over.
pub const STATE_VERSION: i64 = 2;

/// A JSON number as `JSON.stringify` keeps it: whole values without a fraction.
pub fn number(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        Value::from(value as i64)
    } else {
        serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
    }
}

/// `String(value)` of a number.
pub fn js_text(value: f64) -> String {
    crate::cloud_send::manifest::js_number(value)
}

pub fn as_number(value: Option<&Value>) -> f64 {
    value.and_then(Value::as_f64).unwrap_or(f64::NAN)
}

pub fn empty_state() -> Map<String, Value> {
    let mut state = Map::new();
    state.insert("version".into(), Value::from(STATE_VERSION));
    state.insert("lastScanAt".into(), Value::Null);
    state.insert("fingerprint".into(), Value::Null);
    state.insert("queueDueAt".into(), Value::Null);
    state.insert("logs".into(), Value::Object(Map::new()));
    state.insert("seen".into(), Value::Object(Map::new()));
    state
}

fn finite(value: &Value) -> bool {
    value.as_f64().is_some_and(f64::is_finite)
}

pub fn read_state(out: &Path) -> Map<String, Value> {
    let Ok(text) = fs::read_to_string(out.join(STATE_FILE)) else {
        return empty_state();
    };
    let Ok(Value::Object(parsed)) = crate::json_input::from_str::<Value>(&text) else {
        return empty_state();
    };
    if parsed.get("version").and_then(Value::as_f64) != Some(STATE_VERSION as f64) {
        return empty_state();
    }
    // a damaged field starts the whole state over rather than failing every scan
    if !parsed.get("logs").is_some_and(Value::is_object)
        || !parsed.get("seen").is_some_and(Value::is_object)
    {
        return empty_state();
    }
    let last = parsed.get("lastScanAt");
    if last != Some(&Value::Null) && !last.is_some_and(finite) {
        return empty_state();
    }
    let fingerprint = parsed.get("fingerprint");
    if !matches!(fingerprint, Some(Value::String(_) | Value::Null)) {
        return empty_state();
    }
    if let Some(due) = parsed.get("queueDueAt")
        && !due.is_null()
        && !finite(due)
    {
        return empty_state();
    }
    let mut state = empty_state();
    for (key, value) in parsed {
        state.insert(key, value);
    }
    state
}

pub type Issues = Map<String, Value>;

pub fn read_issues(out: &Path) -> Issues {
    let mut issues = Map::new();
    let Ok(text) = fs::read_to_string(out.join(ISSUES_FILE)) else {
        return issues;
    };
    for line in text.split('\n') {
        if line.trim_matches(super::normalize::is_js_space).is_empty() {
            continue;
        }
        // a damaged line costs that one issue, not the file
        let Ok(issue) = crate::json_input::from_str::<Value>(line) else {
            continue;
        };
        if let Some(sig) = issue.get("sig").and_then(Value::as_str) {
            issues.insert(sig.to_owned(), issue);
        }
    }
    issues
}

fn seen(state: &mut Map<String, Value>) -> &mut Map<String, Value> {
    let entry = state
        .entry("seen")
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    entry.as_object_mut().expect("seen is an object")
}

fn record_seen(state: &mut Map<String, Value>, observation: &Observation) -> Option<f64> {
    let key = format!("{}:{}", observation.kind, observation.occurrence);
    let seen = seen(state);
    let previous = seen.get(&key).map(|value| as_number(Some(value)));
    seen.insert(key, number(js_max(previous.unwrap_or(0.0), observation.at)));
    previous
}

/// `Math.max`, where NaN wins.
pub fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.max(b)
    }
}

fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.min(b)
    }
}

pub fn mark_counted<'a>(
    state: &mut Map<String, Value>,
    observations: impl Iterator<Item = &'a Observation>,
) {
    for observation in observations {
        record_seen(state, observation);
    }
}

/// Idempotent: running the same observations twice changes nothing the second time.
pub fn upsert_issues<'a>(
    issues: &mut Issues,
    state: &mut Map<String, Value>,
    observations: impl Iterator<Item = &'a Observation>,
) -> (Vec<String>, usize) {
    let mut touched: Vec<String> = Vec::new();
    let mut added = 0;
    for observation in observations {
        if record_seen(state, observation).is_some() {
            continue;
        }
        added += 1;
        let mut issue = match issues.get(&observation.signature) {
            Some(Value::Object(issue)) => issue.clone(),
            _ => {
                let mut issue = Map::new();
                issue.insert("sig".into(), observation.signature.clone().into());
                issue.insert("kind".into(), observation.kind.into());
                issue.insert("title".into(), observation.title.clone().into());
                issue.insert("origin".into(), observation.origin.as_str().into());
                issue.insert("severity".into(), observation.severity.into());
                issue.insert("firstAt".into(), number(observation.at));
                issue.insert("lastAt".into(), number(observation.at));
                issue.insert("count".into(), Value::from(0));
                issue.insert("wastedTurns".into(), Value::from(0));
                issue.insert("evidenceRef".into(), observation.evidence());
                issue
            }
        };
        let count = as_number(issue.get("count")) + 1.0;
        issue.insert("count".into(), number(count));
        let first = js_min(as_number(issue.get("firstAt")), observation.at);
        issue.insert("firstAt".into(), number(first));
        if observation.at >= as_number(issue.get("lastAt")) || count == 1.0 {
            issue.insert("lastAt".into(), number(observation.at));
            issue.insert("title".into(), observation.title.clone().into());
            issue.insert("evidenceRef".into(), observation.evidence());
            for (field, value) in observation.optional_fields() {
                match value {
                    Some(value) => {
                        issue.insert(field.into(), value);
                    }
                    None => {
                        issue.shift_remove(field);
                    }
                }
            }
        }
        if let Some(turn) = observation
            .turn_id
            .as_deref()
            .filter(|turn| !turn.is_empty())
        {
            let key = format!("turn:{}:{turn}", observation.signature);
            let seen = seen(state);
            let previous = seen.get(&key).map(|value| as_number(Some(value)));
            if previous.is_none() {
                let wasted = as_number(issue.get("wastedTurns")) + 1.0;
                issue.insert("wastedTurns".into(), number(wasted));
            }
            seen.insert(key, number(js_max(previous.unwrap_or(0.0), observation.at)));
        }
        issues.insert(observation.signature.clone(), Value::Object(issue));
        if !touched.contains(&observation.signature) {
            touched.push(observation.signature.clone());
        }
    }
    (touched, added)
}

pub fn prune_seen(state: &mut Map<String, Value>, before: f64) {
    seen(state).retain(|_, at| as_number(Some(at)).is_nan() || as_number(Some(at)) >= before);
}

/// Newest first, as JavaScript's stable sort on `b.lastAt - a.lastAt` leaves them.
pub fn newest_first(issues: &Issues) -> Vec<&Value> {
    let mut sorted: Vec<&Value> = issues.values().collect();
    sorted.sort_by(|a, b| {
        let difference = as_number(b.get("lastAt")) - as_number(a.get("lastAt"));
        difference
            .partial_cmp(&0.0)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    sorted
}

pub fn write_sentinel_files(
    out: &Path,
    issues: &Issues,
    state: &Map<String, Value>,
) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(out)?;
    let _ = fs::set_permissions(out, fs::Permissions::from_mode(0o700));
    let lines: Vec<String> = newest_first(issues)
        .into_iter()
        .map(Value::to_string)
        .collect();
    let text = if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    };
    write_private(&out.join(ISSUES_FILE), &text, true)?;
    write_private(
        &out.join(STATE_FILE),
        &format!("{}\n", Value::Object(state.clone())),
        false,
    )
}

/// A reader, or a scan killed while writing, sees the whole old file or the whole new one.
fn write_private(path: &Path, text: &str, durable: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    temp.write_all(text.as_bytes())?;
    if durable {
        temp.as_file().sync_all()?;
    }
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}
