//! Changes to a saved Skill Burger's steps (`skill-burger/edit.ts` of pinned Node), from the bot when a person asks
//! ("if it's support, make a Linear issue"): add a case with its steps, take a case away, or put a condition on a step.
//! Each change applies at once and keeps the copy it replaced for a day, so its Undo can put that back.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::data::js_len;
use crate::skill_burger::format::{
    case_of, parse_step, step_issue, zod_string_issue, zod_type, zod_unknown_keys,
};

const UNDO_KEPT_MS: i64 = 24 * 60 * 60_000;

/// `caseName`: trimmed, 1 to 40 characters of letters, numbers, spaces, apostrophes, ampersands and hyphens.
fn case_name(value: &Value) -> Option<String> {
    static CASE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[\p{L}\p{N}][\p{L}\p{N} '&-]*\z").expect("case name"));
    let text = crate::js_data::trim(value.as_str()?);
    ((1..=40).contains(&js_len(text)) && CASE.is_match(text)).then(|| text.to_owned())
}

/// A change `editSchema` accepted.
pub enum Edit {
    AddCase {
        decide: Map<String, Value>,
        case: String,
        steps: Vec<Value>,
    },
    RemoveCase {
        decide: String,
        case: String,
    },
    SetWhen {
        step: String,
        when: Option<Value>,
    },
}

const ACTIONS: &str =
    "Invalid discriminator value. Expected 'add_case' | 'remove_case' | 'set_when'";
const CASE_PATTERN: &str =
    "Invalid string: must match pattern /^[\\p{L}\\p{N}][\\p{L}\\p{N} '&-]*$/u";

/// zod's first message for `caseName`, or the trimmed name.
fn case_issue(value: Option<&Value>) -> Result<String, String> {
    let Some(text) = value.and_then(Value::as_str) else {
        return Err(format!(
            "Invalid input: expected string, received {}",
            zod_type(value)
        ));
    };
    let text = crate::js_data::trim(text);
    if js_len(text) < 1 {
        return Err("Too small: expected string to have >=1 characters".into());
    }
    if js_len(text) > 40 {
        return Err("Too big: expected string to have <=40 characters".into());
    }
    match case_name(&Value::String(text.to_owned())) {
        Some(name) => Ok(name),
        None => Err(CASE_PATTERN.into()),
    }
}

/// zod's first message for an object field that must be there.
fn object_issue(value: Option<&Value>) -> Option<String> {
    (!value.is_some_and(Value::is_object)).then(|| {
        format!(
            "Invalid input: expected object, received {}",
            zod_type(value)
        )
    })
}

/// `editSchema.safeParse`: the change, or the message of the first issue zod reports.
pub fn parse_edit(body: &Map<String, Value>) -> Result<Edit, String> {
    let optional_string =
        |object: &Map<String, Value>, key: &str, min: usize, max: usize| -> Option<String> {
            object
                .get(key)
                .and_then(|value| zod_string_issue(Some(value), min, max))
        };
    match body.get("action").and_then(Value::as_str) {
        Some("add_case") => {
            if let Some(issue) = object_issue(body.get("decide")) {
                return Err(issue);
            }
            let decide = body["decide"].as_object().cloned().unwrap_or_default();
            if let Some(id) = decide.get("id") {
                match id.as_str() {
                    None => {
                        return Err(format!(
                            "Invalid input: expected string, received {}",
                            zod_type(Some(id))
                        ));
                    }
                    Some(id)
                        if !(1..=40).contains(&id.len())
                            || !id.bytes().all(|b| {
                                b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'
                            }) =>
                    {
                        return Err("Invalid string: must match pattern /^[a-z0-9_]{1,40}$/".into());
                    }
                    Some(_) => {}
                }
            }
            if let Some(issue) = optional_string(&decide, "after", 0, usize::MAX)
                .or_else(|| optional_string(&decide, "label", 1, 120))
                .or_else(|| optional_string(&decide, "prompt", 1, 2_000))
            {
                return Err(issue);
            }
            if let Some(input) = decide.get("input") {
                let Some(object) = input.as_object() else {
                    return Err(format!(
                        "Invalid input: expected object, received {}",
                        zod_type(Some(input))
                    ));
                };
                if let Some(issue) = zod_string_issue(object.get("$step"), 0, usize::MAX)
                    .or_else(|| optional_string(object, "path", 0, 200))
                    .or_else(|| zod_unknown_keys(object, &["$step", "path"]))
                {
                    return Err(issue);
                }
            }
            if let Some(issue) =
                zod_unknown_keys(&decide, &["id", "after", "label", "prompt", "input"])
            {
                return Err(issue);
            }
            let case = case_issue(body.get("case"))?;
            let steps = match body.get("steps") {
                Some(Value::Array(steps)) if steps.len() <= 20 => steps.clone(),
                Some(Value::Array(_)) => {
                    return Err("Too big: expected array to have <=20 items".into());
                }
                other => {
                    return Err(format!(
                        "Invalid input: expected array, received {}",
                        zod_type(other)
                    ));
                }
            };
            if let Some(issue) = zod_unknown_keys(body, &["action", "decide", "case", "steps"]) {
                return Err(issue);
            }
            Ok(Edit::AddCase {
                decide,
                case,
                steps,
            })
        }
        Some("remove_case") => {
            if let Some(issue) = zod_string_issue(body.get("decide"), 0, usize::MAX) {
                return Err(issue);
            }
            let decide = body["decide"].as_str().unwrap_or_default().to_owned();
            let case = case_issue(body.get("case"))?;
            if let Some(issue) = zod_unknown_keys(body, &["action", "decide", "case"]) {
                return Err(issue);
            }
            Ok(Edit::RemoveCase { decide, case })
        }
        Some("set_when") => {
            if let Some(issue) = zod_string_issue(body.get("step"), 0, usize::MAX) {
                return Err(issue);
            }
            let step = body["step"].as_str().unwrap_or_default().to_owned();
            let when = match body.get("when") {
                Some(Value::Null) => None,
                Some(Value::Object(when)) => {
                    if let Some(issue) = zod_string_issue(when.get("$step"), 0, usize::MAX)
                        .or_else(|| optional_string(when, "path", 0, 200))
                    {
                        return Err(issue);
                    }
                    if !when
                        .get("op")
                        .and_then(Value::as_str)
                        .is_some_and(|op| ["eq", "ne", "gt", "lt", "exists"].contains(&op))
                    {
                        return Err("Invalid option: expected one of \"eq\"|\"ne\"|\"gt\"|\"lt\"|\"exists\"".into());
                    }
                    if let Some(issue) = zod_unknown_keys(when, &["$step", "path", "op", "value"]) {
                        return Err(issue);
                    }
                    let mut kept = Map::new();
                    for key in ["$step", "path", "op", "value"] {
                        if let Some(value) = when.get(key) {
                            kept.insert(key.into(), value.clone());
                        }
                    }
                    Some(Value::Object(kept))
                }
                other => {
                    return Err(format!(
                        "Invalid input: expected object, received {}",
                        zod_type(other)
                    ));
                }
            };
            if let Some(issue) = zod_unknown_keys(body, &["action", "step", "when"]) {
                return Err(issue);
            }
            Ok(Edit::SetWhen { step, when })
        }
        _ => Err(ACTIONS.into()),
    }
}

fn next_id(steps: &[Value], stem: &str) -> String {
    (1..)
        .map(|n| format!("{stem}{n}"))
        .find(|id| !steps.iter().any(|step| step["id"] == id.as_str()))
        .expect("an unused id")
}

/// `rewriteRefs`: each `{"$step": old}` that names one of the added steps points at its new id.
fn rewrite_refs(node: &Value, renamed: &[(String, String)]) -> Value {
    match node {
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| rewrite_refs(item, renamed))
                .collect(),
        ),
        Value::Object(record) => {
            if let Some(new) = record
                .get("$step")
                .and_then(Value::as_str)
                .and_then(|old| renamed.iter().find(|(from, _)| from == old))
            {
                let mut moved = record.clone();
                moved.insert("$step".into(), json!(new.1));
                return Value::Object(moved);
            }
            Value::Object(
                record
                    .iter()
                    .map(|(key, value)| (key.clone(), rewrite_refs(value, renamed)))
                    .collect(),
            )
        }
        other => other.clone(),
    }
}

/// `applyEdit`: the workflow with `edit` made, or what is wrong with it.
pub fn apply_edit(workflow: &Value, edit: &Edit) -> Result<Value, String> {
    let mut steps: Vec<Value> = workflow["steps"].as_array().cloned().unwrap_or_default();
    let mut out = workflow.clone();
    match edit {
        Edit::SetWhen { step, when } => {
            let at = steps
                .iter()
                .position(|one| one["id"] == step.as_str())
                .ok_or_else(|| format!("there is no step {step}"))?;
            let mut rest = steps[at].as_object().cloned().unwrap_or_default();
            rest.shift_remove("when");
            if let Some(when) = when {
                rest.insert("when".into(), when.clone());
            }
            steps[at] = Value::Object(rest);
        }
        Edit::RemoveCase { decide, case } => {
            let at = steps.iter().position(|one| one["id"] == decide.as_str());
            let Some(found) = at
                .map(|at| steps[at].clone())
                .filter(|one| one["kind"] == "decide")
            else {
                return Err(format!("there is no decide step {decide}"));
            };
            let mut removed: Vec<String> = Vec::new();
            let kept: Vec<Value> = steps
                .iter()
                .filter(|step| match case_of(step) {
                    Some((on, chosen))
                        if (on == *decide && chosen == *case) || removed.contains(&on) =>
                    {
                        removed.push(step["id"].as_str().unwrap_or_default().to_owned());
                        false
                    }
                    _ => true,
                })
                .cloned()
                .collect();
            let cases: Vec<Value> = found["cases"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|one| *one != case.as_str())
                .cloned()
                .collect();
            let mut next = found.as_object().cloned().unwrap_or_default();
            next.insert("cases".into(), Value::Array(cases.clone()));
            if let Some(rules) = found.get("rules").and_then(Value::as_array) {
                next.insert(
                    "rules".into(),
                    Value::Array(
                        rules
                            .iter()
                            .filter(|rule| rule["case"] != case.as_str())
                            .cloned()
                            .collect(),
                    ),
                );
            }
            if found["otherwise"] == case.as_str() {
                next.shift_remove("otherwise");
            }
            steps = if cases.is_empty() {
                kept.into_iter()
                    .filter(|step| step["id"] != decide.as_str())
                    .collect()
            } else {
                kept.into_iter()
                    .map(|step| {
                        if step["id"] == decide.as_str() {
                            Value::Object(next.clone())
                        } else {
                            step
                        }
                    })
                    .collect()
            };
        }
        Edit::AddCase {
            decide,
            case,
            steps: added_steps,
        } => {
            let mut decide_id = decide.get("id").and_then(Value::as_str).map(str::to_owned);
            let mut at = decide_id
                .as_ref()
                .and_then(|id| steps.iter().position(|step| step["id"] == id.as_str()));
            if let (Some(id), None) = (&decide_id, at) {
                return Err(format!("there is no decide step {id}"));
            }
            if let Some(found) = at {
                if steps[found]["kind"] != "decide" {
                    return Err(format!(
                        "step {} is not a decide step",
                        decide_id.clone().unwrap_or_default()
                    ));
                }
                let cases = steps[found]["cases"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if !cases.iter().any(|one| one == case.as_str()) {
                    let mut grown = cases;
                    grown.push(json!(case));
                    grown.truncate(8);
                    steps[found]["cases"] = Value::Array(grown);
                }
            } else {
                let after = match decide.get("after").and_then(Value::as_str) {
                    Some(after) => steps
                        .iter()
                        .position(|step| step["id"] == after)
                        .ok_or_else(|| format!("there is no step {after}"))?,
                    None => steps
                        .len()
                        .checked_sub(1)
                        .ok_or_else(|| "there is no step undefined".to_owned())?,
                };
                let id = next_id(
                    workflow["steps"].as_array().map_or(&[][..], Vec::as_slice),
                    "d",
                );
                let label = decide
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or("Which case is it");
                let prompt = decide.get("prompt").and_then(Value::as_str).map_or_else(
                    || {
                        crate::js_data::trim(&format!(
                            "Which case is this? {}",
                            decide
                                .get("label")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                        ))
                        .to_owned()
                    },
                    str::to_owned,
                );
                let mut fork = Map::new();
                fork.insert("id".into(), json!(id));
                fork.insert("kind".into(), json!("decide"));
                fork.insert("label".into(), json!(label));
                fork.insert("cases".into(), json!([case]));
                fork.insert("prompt".into(), json!(prompt));
                if let Some(input) = decide.get("input") {
                    fork.insert("input".into(), input.clone());
                }
                steps.insert(after + 1, Value::Object(fork));
                decide_id = Some(id);
                at = Some(after + 1);
            }
            let decide_id = decide_id.expect("a decide step");
            let at = at.expect("its place");
            let end = (at + 1..steps.len())
                .rev()
                .find(|index| case_of(&steps[*index]).is_some_and(|(on, _)| on == decide_id))
                .unwrap_or(at);
            let mut added: Vec<Value> = Vec::new();
            let mut renamed: Vec<(String, String)> = Vec::new();
            for raw in added_steps {
                let all: Vec<Value> = steps.iter().chain(added.iter()).cloned().collect();
                let id = next_id(&all, "c");
                if let Some(own) = raw.get("id").and_then(Value::as_str) {
                    renamed.retain(|(from, _)| from != own);
                    renamed.push((own.to_owned(), id.clone()));
                }
                let mut candidate = match rewrite_refs(raw, &renamed) {
                    Value::Object(object) => object,
                    _ => Map::new(),
                };
                candidate.insert("id".into(), json!(id));
                candidate.insert(
                    "when".into(),
                    json!({ "$step": decide_id, "path": "case", "op": "eq", "value": case }),
                );
                let candidate = Value::Object(candidate);
                let checked = parse_step(&candidate).ok_or_else(|| {
                    format!(
                        "a step isn't one a Skill Burger can run: {}",
                        step_issue(&candidate)
                    )
                })?;
                added.push(checked);
            }
            let tail = steps.split_off(end + 1);
            steps.extend(added);
            steps.extend(tail);
        }
    }
    out["steps"] = Value::Array(steps);
    Ok(out)
}

/// What a change replaced.
pub struct Kept {
    pub name: String,
    pub previous: Value,
    pub sha256: String,
}

/// `createEditUndo`: what each change replaced, by id, kept a day.
#[derive(Default)]
pub struct EditUndo {
    kept: Mutex<HashMap<String, (Kept, i64)>>,
}

impl EditUndo {
    pub fn keep(&self, name: &str, previous: Value, sha256: &str, now: i64) -> String {
        let mut kept = self
            .kept
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        kept.retain(|_, (_, at)| now - *at <= UNDO_KEPT_MS);
        let id = uuid::Uuid::new_v4().to_string();
        kept.insert(
            id.clone(),
            (
                Kept {
                    name: name.to_owned(),
                    previous,
                    sha256: sha256.to_owned(),
                },
                now,
            ),
        );
        id
    }

    pub fn take(&self, id: &str) -> Option<Kept> {
        self.kept
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(id)
            .map(|(kept, _)| kept)
    }
}
