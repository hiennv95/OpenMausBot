//! `shared/skill-burger/format.ts` of pinned Node: a saved Skill Burger's `workflow.json`, checked and put in the key order
//! pinned Node's schema gives it, since its revision hashes that text.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::data::{js_len, js_slice};

pub const WORKFLOW_FILE: &str = "workflow.json";
pub const WORKFLOW_TAG: &str = "workflow";
const MAX_STEPS: usize = 40;

type Checked = Option<Value>;

fn regex(pattern: &'static str) -> Regex {
    Regex::new(pattern).expect("workflow pattern")
}

fn text_between(value: &Value, min: usize, max: usize) -> Checked {
    let text = value.as_str()?;
    (min..=max).contains(&js_len(text)).then(|| value.clone())
}

fn only(object: &Map<String, Value>, keys: &[&str]) -> bool {
    object.keys().all(|key| keys.contains(&key.as_str()))
}

/// Copies `keys` that are there, in order, each checked by `check`.
fn take(
    out: &mut Map<String, Value>,
    from: &Map<String, Value>,
    key: &str,
    check: impl Fn(&Value) -> Checked,
) -> Option<()> {
    if let Some(value) = from.get(key) {
        out.insert(key.into(), check(value)?);
    }
    Some(())
}

fn need(
    out: &mut Map<String, Value>,
    from: &Map<String, Value>,
    key: &str,
    check: impl Fn(&Value) -> Checked,
) -> Option<()> {
    out.insert(key.into(), check(from.get(key)?)?);
    Some(())
}

fn any(value: &Value) -> Checked {
    Some(value.clone())
}

fn arg_name(name: &str) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| regex(r"\A[a-z][a-z0-9_]{0,39}\z"));
    NAME.is_match(name)
}

fn step_id(id: &str) -> bool {
    static ID: LazyLock<Regex> = LazyLock::new(|| regex(r"\A[a-z0-9_]{1,40}\z"));
    ID.is_match(id)
}

/// A reference: `{"$arg": name}` or `{"$step": id, "path"?}`.
fn reference(value: &Value) -> Checked {
    let object = value.as_object()?;
    let mut out = Map::new();
    if object.contains_key("$arg") && only(object, &["$arg"]) {
        let name = object["$arg"].as_str().filter(|name| arg_name(name))?;
        out.insert("$arg".into(), Value::String(name.into()));
        return Some(Value::Object(out));
    }
    if !only(object, &["$step", "path"]) {
        return None;
    }
    need(&mut out, object, "$step", |id| {
        id.as_str().filter(|id| step_id(id)).map(|_| id.clone())
    })?;
    take(&mut out, object, "path", |path| text_between(path, 0, 200))?;
    Some(Value::Object(out))
}

const OPS: [&str; 5] = ["eq", "ne", "gt", "lt", "exists"];

fn op(value: &Value) -> Checked {
    value
        .as_str()
        .filter(|op| OPS.contains(op))
        .map(|_| value.clone())
}

fn condition(value: &Value, extra: &[&str]) -> Option<Map<String, Value>> {
    let object = value.as_object()?;
    let mut keys = vec!["$step", "path", "op", "value"];
    keys.extend_from_slice(extra);
    if !only(object, &keys) {
        return None;
    }
    let mut out = Map::new();
    need(&mut out, object, "$step", |step| {
        step.as_str().map(|_| step.clone())
    })?;
    take(&mut out, object, "path", |path| text_between(path, 0, 200))?;
    need(&mut out, object, "op", op)?;
    take(&mut out, object, "value", any)?;
    Some(out)
}

/// `caseName`: trimmed first, then a few plain words.
fn case_name(value: &Value) -> Checked {
    static CASE: LazyLock<Regex> = LazyLock::new(|| regex(r"\A[\p{L}\p{N}][\p{L}\p{N} '&-]*\z"));
    let trimmed = crate::js_data::trim(value.as_str()?);
    ((1..=40).contains(&js_len(trimmed)) && CASE.is_match(trimmed))
        .then(|| Value::String(trimmed.into()))
}

fn workflow_text(value: &Value) -> Checked {
    if value.is_string() {
        return text_between(value, 1, 8_000);
    }
    let parts = value
        .as_array()
        .filter(|parts| (1..=40).contains(&parts.len()))?;
    parts
        .iter()
        .map(|part| {
            if part.is_string() {
                text_between(part, 0, 8_000)
            } else {
                reference(part)
            }
        })
        .collect::<Option<Vec<_>>>()
        .map(Value::Array)
}

fn check(value: &Value) -> Checked {
    if value.is_boolean() {
        return Some(value.clone());
    }
    let object = value
        .as_object()
        .filter(|object| only(object, &["says", "rule"]))?;
    let mut out = Map::new();
    need(&mut out, object, "says", |says| {
        text_between(says, 1, 1_000)
    })?;
    take(&mut out, object, "rule", |rule| {
        let rule = rule
            .as_object()
            .filter(|rule| only(rule, &["path", "op", "value"]))?;
        let mut kept = Map::new();
        take(&mut kept, rule, "path", |path| text_between(path, 0, 200))?;
        need(&mut kept, rule, "op", op)?;
        take(&mut kept, rule, "value", any)?;
        Some(Value::Object(kept))
    })?;
    Some(Value::Object(out))
}

fn teammate(value: &Value) -> Checked {
    let object = value
        .as_object()
        .filter(|object| only(object, &["id", "name", "role"]))?;
    let mut out = Map::new();
    take(&mut out, object, "id", |id| text_between(id, 1, 128))?;
    need(&mut out, object, "name", |name| text_between(name, 1, 80))?;
    take(&mut out, object, "role", |role| text_between(role, 0, 120))?;
    Some(Value::Object(out))
}

fn int_between(value: &Value, min: i64, max: i64) -> Checked {
    let number = value.as_f64()?;
    (number.fract() == 0.0 && number >= min as f64 && number <= max as f64).then(|| value.clone())
}

fn coordinate(value: &Value) -> Checked {
    let number = value.as_f64()?;
    (number.is_finite() && (0.0..=32_767.0).contains(&number)).then(|| value.clone())
}

fn point(value: &Value) -> Checked {
    let object = value
        .as_object()
        .filter(|object| only(object, &["x", "y"]))?;
    let mut out = Map::new();
    need(&mut out, object, "x", coordinate)?;
    need(&mut out, object, "y", coordinate)?;
    Some(Value::Object(out))
}

fn strings(value: &Value, count: (usize, usize), each: (usize, usize)) -> Checked {
    let items = value
        .as_array()
        .filter(|items| (count.0..=count.1).contains(&items.len()))?;
    items
        .iter()
        .all(|item| text_between(item, each.0, each.1).is_some())
        .then(|| value.clone())
}

const ACTION_TOOLS: [&str; 12] = [
    "click",
    "double_click",
    "right_click",
    "type_text",
    "set_value",
    "press_key",
    "hotkey",
    "scroll",
    "drag",
    "invoke_menu",
    "launch_app",
    "bring_to_front",
];

fn computer_action(value: &Value) -> Checked {
    let object = value.as_object()?;
    let keys = [
        "tool",
        "app",
        "window",
        "element",
        "point",
        "to",
        "screen",
        "text",
        "key",
        "keys",
        "modifiers",
        "button",
        "count",
        "direction",
        "amount",
        "by",
        "menuPath",
        "foreground",
    ];
    if !only(object, &keys) {
        return None;
    }
    let mut out = Map::new();
    need(&mut out, object, "tool", |tool| {
        tool.as_str()
            .filter(|tool| ACTION_TOOLS.contains(tool))
            .map(|_| tool.clone())
    })?;
    take(&mut out, object, "app", |app| {
        let app = app
            .as_object()
            .filter(|app| only(app, &["bundleId", "name"]))?;
        let mut kept = Map::new();
        take(&mut kept, app, "bundleId", |id| text_between(id, 1, 255))?;
        take(&mut kept, app, "name", |name| text_between(name, 1, 255))?;
        Some(Value::Object(kept))
    })?;
    take(&mut out, object, "window", |window| {
        let window = window
            .as_object()
            .filter(|window| only(window, &["title", "width", "height"]))?;
        let mut kept = Map::new();
        need(&mut kept, window, "title", |title| {
            text_between(title, 0, 500)
        })?;
        take(&mut kept, window, "width", |width| {
            int_between(width, 1, 32_767)
        })?;
        take(&mut kept, window, "height", |height| {
            int_between(height, 1, 32_767)
        })?;
        Some(Value::Object(kept))
    })?;
    take(&mut out, object, "element", |element| {
        let element = element
            .as_object()
            .filter(|element| only(element, &["role", "label", "path"]))?;
        let mut kept = Map::new();
        need(&mut kept, element, "role", |role| {
            text_between(role, 1, 100)
        })?;
        need(&mut kept, element, "label", |label| {
            text_between(label, 1, 500)
        })?;
        need(&mut kept, element, "path", |path| {
            strings(path, (0, 40), (0, 600))
        })?;
        Some(Value::Object(kept))
    })?;
    take(&mut out, object, "point", point)?;
    take(&mut out, object, "to", point)?;
    take(&mut out, object, "screen", |screen| {
        let screen = screen
            .as_object()
            .filter(|screen| only(screen, &["width", "height"]))?;
        let mut kept = Map::new();
        need(&mut kept, screen, "width", |width| {
            int_between(width, 1, 32_767)
        })?;
        need(&mut kept, screen, "height", |height| {
            int_between(height, 1, 32_767)
        })?;
        Some(Value::Object(kept))
    })?;
    take(&mut out, object, "text", |text| {
        if text.is_string() {
            text_between(text, 0, 4_000)
        } else {
            reference(text)
        }
    })?;
    take(&mut out, object, "key", |key| text_between(key, 1, 100))?;
    take(&mut out, object, "keys", |keys| {
        strings(keys, (1, 8), (1, 40))
    })?;
    take(&mut out, object, "modifiers", |modifiers| {
        strings(modifiers, (0, 6), (1, 40))
    })?;
    take(&mut out, object, "button", |button| {
        button
            .as_str()
            .filter(|b| ["left", "right", "middle"].contains(b))
            .map(|_| button.clone())
    })?;
    take(&mut out, object, "count", |count| int_between(count, 1, 3))?;
    take(&mut out, object, "direction", |d| {
        d.as_str()
            .filter(|d| ["up", "down", "left", "right"].contains(d))
            .map(|_| d.clone())
    })?;
    take(&mut out, object, "amount", |amount| {
        int_between(amount, 1, 50)
    })?;
    take(&mut out, object, "by", |by| {
        by.as_str()
            .filter(|by| ["line", "page"].contains(by))
            .map(|_| by.clone())
    })?;
    take(&mut out, object, "menuPath", |path| {
        strings(path, (1, 8), (1, 200))
    })?;
    take(&mut out, object, "foreground", |flag| {
        (flag == &Value::Bool(true)).then(|| flag.clone())
    })?;
    Some(Value::Object(out))
}

/// `computerActionProblem`: why an action can't be found again in its place.
pub(crate) fn computer_action_problem(action: &Map<String, Value>, on: &str) -> Option<String> {
    let tool = action["tool"].as_str().unwrap_or_default();
    let has = |key: &str| action.contains_key(key);
    let truthy = |key: &str| {
        action.get(key).is_some_and(|value| {
            !value.is_null()
                && value != &Value::Bool(false)
                && value != &Value::String(String::new())
        })
    };
    let pointer = ["click", "double_click", "right_click", "scroll", "drag"].contains(&tool);
    if ["type_text", "set_value"].contains(&tool) && !has("text") {
        return Some(format!("{tool} needs text"));
    }
    if tool == "press_key" && !truthy("key") {
        return Some("press_key needs a key".into());
    }
    if tool == "hotkey" && !has("keys") {
        return Some("hotkey needs keys".into());
    }
    if tool == "drag" && (!has("point") || !has("to")) {
        return Some("drag needs a start and an end".into());
    }
    if tool == "scroll" && !has("direction") {
        return Some("scroll needs a direction".into());
    }
    if on == "cloud" {
        if has("app") || has("window") || has("element") || has("menuPath") {
            return Some("a cloud computer action has only a point on the screen".into());
        }
        if [
            "set_value",
            "invoke_menu",
            "launch_app",
            "bring_to_front",
            "hotkey",
        ]
        .contains(&tool)
        {
            return Some(format!("the cloud computer has no {tool}"));
        }
        if pointer && (!has("point") || !has("screen")) {
            return Some(format!("{tool} needs a point and the screen's size"));
        }
        return None;
    }
    let app = action.get("app");
    let named = |key: &str| {
        app.and_then(|app| app.get(key))
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty())
    };
    if !named("bundleId") && !named("name") {
        return Some("the action does not name its app".into());
    }
    if tool == "invoke_menu" && (!has("menuPath") || !has("window")) {
        return Some("invoke_menu needs its window and menu path".into());
    }
    if has("element") && !has("window") {
        return Some("an element needs its window".into());
    }
    let sized = action.get("window").is_some_and(|window| {
        window
            .get("width")
            .and_then(Value::as_f64)
            .is_some_and(|w| w != 0.0)
            && window
                .get("height")
                .and_then(Value::as_f64)
                .is_some_and(|h| h != 0.0)
    });
    if has("point") && !sized {
        return Some("a point needs its window's size".into());
    }
    if pointer && !has("element") && !has("point") {
        return Some(format!("{tool} needs an element or a point"));
    }
    if ["press_key", "hotkey"].contains(&tool) && !has("element") && !has("window") {
        return Some("a key needs its window".into());
    }
    None
}

const WHERE: [&str; 5] = ["app", "browser", "bot", "vm", "yourComputer"];

fn web_address(value: &Value) -> Checked {
    let text = value.as_str()?;
    url::Url::parse(text).ok().map(|_| value.clone())
}

/// One step, in the schema's key order: the common fields, its kind, then its own.
fn step(value: &Value) -> Checked {
    let object = value.as_object()?;
    let kind = object.get("kind")?.as_str()?;
    let own: &[&str] = match kind {
        "shell" => &["run", "cwd", "stdin"],
        "app" => &["app", "tool", "args", "account"],
        "browser" => &["action", "url"],
        "file" => &["path", "content"],
        "ai" => &["deterministic", "prompt", "input", "example"],
        "delegate" => &["tasks", "consult", "review"],
        "computer" => &["on", "actions"],
        "decide" => &["cases", "rules", "otherwise", "prompt", "input"],
        _ => return None,
    };
    let mut keys = vec!["id", "label", "when", "timeoutMs", "check", "where", "kind"];
    keys.extend_from_slice(own);
    if !only(object, &keys) {
        return None;
    }
    let mut out = Map::new();
    need(&mut out, object, "id", |id| {
        id.as_str().filter(|id| step_id(id)).map(|_| id.clone())
    })?;
    need(&mut out, object, "label", |label| {
        text_between(label, 1, 120)
    })?;
    take(&mut out, object, "when", |when| {
        condition(when, &[]).map(Value::Object)
    })?;
    take(&mut out, object, "timeoutMs", |ms| {
        int_between(ms, 1_000, 600_000)
    })?;
    take(&mut out, object, "check", check)?;
    take(&mut out, object, "where", |place| {
        place
            .as_str()
            .filter(|place| WHERE.contains(place))
            .map(|_| place.clone())
    })?;
    out.insert("kind".into(), Value::String(kind.into()));
    match kind {
        "shell" => {
            need(&mut out, object, "run", |run| text_between(run, 1, 20_000))?;
            take(&mut out, object, "cwd", |cwd| text_between(cwd, 0, 1_000))?;
            take(&mut out, object, "stdin", reference)?;
        }
        "app" => {
            need(&mut out, object, "app", |app| text_between(app, 1, 64))?;
            need(&mut out, object, "tool", |tool| text_between(tool, 1, 200))?;
            need(&mut out, object, "args", |args| {
                args.is_object().then(|| args.clone())
            })?;
            take(&mut out, object, "account", |account| {
                text_between(account, 0, 200)
            })?;
        }
        "browser" => {
            need(&mut out, object, "action", |action| {
                (action == "open").then(|| action.clone())
            })?;
            need(&mut out, object, "url", |url| {
                if url.is_string() {
                    web_address(url)
                } else {
                    reference(url)
                }
            })?;
        }
        "file" => {
            need(&mut out, object, "path", |path| {
                text_between(path, 1, 1_000)
            })?;
            need(&mut out, object, "content", |content| {
                if content.is_string() {
                    Some(content.clone())
                } else {
                    reference(content)
                }
            })?;
        }
        "ai" => {
            need(&mut out, object, "deterministic", |flag| {
                (flag == &Value::Bool(false)).then(|| flag.clone())
            })?;
            need(&mut out, object, "prompt", |prompt| {
                text_between(prompt, 1, 4_000)
            })?;
            take(&mut out, object, "input", reference)?;
            take(&mut out, object, "example", |example| {
                text_between(example, 0, 4_000)
            })?;
        }
        "delegate" => {
            need(&mut out, object, "tasks", |tasks| {
                let tasks = tasks
                    .as_array()
                    .filter(|tasks| (1..=8).contains(&tasks.len()))?;
                tasks
                    .iter()
                    .map(|task| {
                        let task = task
                            .as_object()
                            .filter(|task| only(task, &["bot", "message", "doneWhen"]))?;
                        let mut kept = Map::new();
                        need(&mut kept, task, "bot", teammate)?;
                        need(&mut kept, task, "message", workflow_text)?;
                        take(&mut kept, task, "doneWhen", |done| {
                            text_between(done, 0, 1_000)
                        })?;
                        Some(Value::Object(kept))
                    })
                    .collect::<Option<Vec<_>>>()
                    .map(Value::Array)
            })?;
            take(&mut out, object, "consult", |flag| {
                flag.is_boolean().then(|| flag.clone())
            })?;
            take(&mut out, object, "review", |review| {
                let review = review
                    .as_object()
                    .filter(|review| only(review, &["rounds", "example"]))?;
                let mut kept = Map::new();
                need(&mut kept, review, "rounds", |rounds| {
                    int_between(rounds, 1, 3)
                })?;
                take(&mut kept, review, "example", |example| {
                    text_between(example, 0, 2_000)
                })?;
                Some(Value::Object(kept))
            })?;
        }
        "computer" => {
            need(&mut out, object, "on", |on| {
                on.as_str()
                    .filter(|on| ["yourComputer", "localVm", "cloud"].contains(on))
                    .map(|_| on.clone())
            })?;
            need(&mut out, object, "actions", |actions| {
                let actions = actions
                    .as_array()
                    .filter(|actions| (1..=24).contains(&actions.len()))?;
                actions
                    .iter()
                    .map(computer_action)
                    .collect::<Option<Vec<_>>>()
                    .map(Value::Array)
            })?;
        }
        _ => {
            need(&mut out, object, "cases", |cases| {
                let cases = cases
                    .as_array()
                    .filter(|cases| (1..=8).contains(&cases.len()))?;
                cases
                    .iter()
                    .map(case_name)
                    .collect::<Option<Vec<_>>>()
                    .map(Value::Array)
            })?;
            take(&mut out, object, "rules", |rules| {
                let rules = rules.as_array().filter(|rules| rules.len() <= 16)?;
                rules
                    .iter()
                    .map(|rule| {
                        let mut kept = condition(rule, &["case"])?;
                        kept.insert("case".into(), case_name(rule.get("case")?)?);
                        Some(Value::Object(kept))
                    })
                    .collect::<Option<Vec<_>>>()
                    .map(Value::Array)
            })?;
            take(&mut out, object, "otherwise", case_name)?;
            take(&mut out, object, "prompt", |prompt| {
                text_between(prompt, 1, 2_000)
            })?;
            take(&mut out, object, "input", reference)?;
        }
    }
    Some(Value::Object(out))
}

/// `caseOf`: the decide step and case a step belongs to.
pub fn case_of(step: &Value) -> Option<(String, String)> {
    let when = step.get("when")?;
    if when.get("path") != Some(&Value::String("case".into())) || when["op"] != "eq" {
        return None;
    }
    Some((
        when["$step"].as_str()?.to_owned(),
        when.get("value")?.as_str()?.to_owned(),
    ))
}

/// `workflowSchema`: the workflow in pinned Node's key order, or None when it does not parse.
pub fn parse_workflow(value: &Value) -> Checked {
    check_workflow(value).ok()
}

/// The workflow's shape, before the checks across its steps.
fn workflow_shape(value: &Value) -> Result<Map<String, Value>, String> {
    let invalid = || "Invalid input".to_owned();
    let object = value
        .as_object()
        .filter(|object| only(object, &["version", "summary", "args", "steps"]))
        .ok_or_else(invalid)?;
    let mut out = Map::new();
    need(&mut out, object, "version", |version| {
        (version.as_f64() == Some(1.0)).then(|| version.clone())
    })
    .ok_or_else(invalid)?;
    need(&mut out, object, "summary", |summary| {
        text_between(summary, 1, 160)
    })
    .ok_or_else(invalid)?;
    need(&mut out, object, "args", |args| {
        let args = args.as_object()?;
        let mut kept = Map::new();
        for (name, arg) in args {
            if !arg_name(name) {
                return None;
            }
            let arg = arg
                .as_object()
                .filter(|arg| only(arg, &["default", "label"]))?;
            let mut one = Map::new();
            take(&mut one, arg, "default", any)?;
            take(&mut one, arg, "label", |label| text_between(label, 0, 80))?;
            kept.insert(name.clone(), Value::Object(one));
        }
        Some(Value::Object(kept))
    })
    .ok_or_else(invalid)?;
    let steps = object
        .get("steps")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?;
    if steps.is_empty() {
        return Err("Too small: expected array to have >=1 items".into());
    }
    if steps.len() > MAX_STEPS {
        return Err(format!(
            "Too big: expected array to have <={MAX_STEPS} items"
        ));
    }
    let steps: Vec<Value> = steps
        .iter()
        .map(step)
        .collect::<Option<Vec<_>>>()
        .ok_or_else(invalid)?;
    out.insert("steps".into(), Value::Array(steps));
    Ok(out)
}

/// `workflowSchema.safeParse`: the workflow in pinned Node's key order, or its issues' messages joined, as the edit
/// routes report them.
pub fn check_workflow(value: &Value) -> Result<Value, String> {
    let out = workflow_shape(value)?;
    let steps = out["steps"].as_array().cloned().unwrap_or_default();
    let mut issues: Vec<String> = Vec::new();
    let mut seen: Vec<&Value> = Vec::new();
    for step in &steps {
        let id = step["id"].as_str().unwrap_or_default();
        if seen.iter().any(|other| other["id"] == id) {
            issues.push(format!("step id {id} is used twice"));
        }
        if step["kind"] == "decide"
            && step
                .get("rules")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
            && step.get("prompt").is_none()
        {
            issues.push(format!("decide step {id} needs rules or a prompt"));
        }
        if step["kind"] == "computer" {
            let on = step["on"].as_str().unwrap_or_default();
            for action in step["actions"].as_array().into_iter().flatten() {
                if let Some(problem) = action
                    .as_object()
                    .and_then(|action| computer_action_problem(action, on))
                {
                    issues.push(format!("computer step {id}: {problem}"));
                }
            }
        }
        if let Some((decide, case)) = case_of(step) {
            match seen
                .iter()
                .rev()
                .find(|other| other["id"] == decide.as_str())
            {
                Some(earlier) if earlier["kind"] == "decide" => {
                    if !earlier["cases"]
                        .as_array()
                        .is_some_and(|cases| cases.iter().any(|one| one == case.as_str()))
                    {
                        issues.push(format!(
                            "step {id} follows case \"{case}\", which {decide} doesn't have"
                        ));
                    }
                }
                _ => issues.push(format!(
                    "step {id} follows a case of {decide}, which is no earlier decide step"
                )),
            }
        }
        seen.push(step);
    }
    if issues.is_empty() {
        Ok(Value::Object(out))
    } else {
        Err(issues.join("; "))
    }
}

/// `workflowStepSchema.safeParse` for one step: the step in the schema's key order.
pub fn parse_step(value: &Value) -> Checked {
    step(value)
}

const PLACE_WORDS: [(&str, &str); 3] = [
    ("vm", "on the cloud computer"),
    ("yourComputer", "on the person's own computer"),
    ("browser", "in the browser"),
];

fn computer_place(on: &str) -> &'static str {
    match on {
        "yourComputer" => "on the person's own computer",
        "localVm" => "on the Local VM",
        _ => "on the cloud computer",
    }
}

/// `teammateNames`: "Kiwi (accessibility tester), Rio and Miso".
pub fn teammate_names(tasks: &[Value], roles: bool) -> String {
    let mut bots: Vec<&Value> = Vec::new();
    for task in tasks {
        let bot = &task["bot"];
        match bots.iter().position(|seen| seen["name"] == bot["name"]) {
            Some(at) => bots[at] = bot,
            None => bots.push(bot),
        }
    }
    let names: Vec<String> = bots
        .iter()
        .map(|bot| {
            let name = bot["name"].as_str().unwrap_or_default();
            match bot["role"]
                .as_str()
                .filter(|role| roles && !role.is_empty())
            {
                Some(role) => format!("{name} ({role})"),
                None => name.to_owned(),
            }
        })
        .collect();
    match names.len() {
        0 => String::new(),
        1 => names[0].clone(),
        n => format!("{} and {}", names[..n - 1].join(", "), names[n - 1]),
    }
}

fn args_used(step: &Value, args: &Map<String, Value>) -> String {
    let text = step.to_string();
    let used: Vec<String> = args
        .iter()
        .filter(|(name, _)| text.contains(&format!("\"$arg\":\"{name}\"")))
        .map(|(name, arg)| match arg.get("default") {
            Some(default) => format!("{name}, default {default}"),
            None => name.clone(),
        })
        .collect();
    if used.is_empty() {
        String::new()
    } else {
        format!(" ({})", used.join("; "))
    }
}

/// `textLine`: a text's words with each gap named.
pub fn text_line(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .map(|part| match part {
                Value::String(text) => text.clone(),
                other => match other.get("$arg").and_then(Value::as_str) {
                    Some(arg) => format!("{{{arg}}}"),
                    None => format!("{{{}}}", other["$step"].as_str().unwrap_or_default()),
                },
            })
            .collect(),
        _ => String::new(),
    }
}

fn spaced(text: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in text.chars() {
        if crate::js_data::is_whitespace(c) {
            gap = true;
        } else {
            if gap {
                out.push(' ');
                gap = false;
            }
            out.push(c);
        }
    }
    if gap {
        out.push(' ');
    }
    out
}

fn step_line(step: &Value, args: &Map<String, Value>) -> String {
    let kind = step["kind"].as_str().unwrap_or_default();
    let label = step["label"].as_str().unwrap_or_default();
    let fork = case_of(step)
        .map(|(decide, case)| format!("[only when {decide} is \"{case}\"] "))
        .unwrap_or_default();
    if kind == "delegate" {
        let tasks = step["tasks"].as_array().cloned().unwrap_or_default();
        let mut done: Vec<String> = Vec::new();
        for task in &tasks {
            if let Some(when) = task["doneWhen"].as_str().filter(|when| !when.is_empty())
                && !done.iter().any(|seen| seen == when)
            {
                done.push(when.to_owned());
            }
        }
        let mut lines = vec![format!(
            "Teammates: {} each get their part at once (coordinate_bots); wait for every reply{}",
            teammate_names(&tasks, true),
            args_used(step, args)
        )];
        for task in &tasks {
            lines.push(format!(
                "   - {}: {}",
                task["bot"]["name"].as_str().unwrap_or_default(),
                js_slice(&spaced(&text_line(&task["message"])), 300)
            ));
        }
        if !done.is_empty() {
            lines.push(format!("   Done when: {}", done.join(" / ")));
        }
        if let Some(review) = step.get("review").filter(|review| review.is_object()) {
            let rounds = review["rounds"].as_i64().unwrap_or(1);
            let example = review["example"]
                .as_str()
                .filter(|example| !example.is_empty())
                .map(|example| format!("; last time: {}", js_slice(&spaced(example), 200)))
                .unwrap_or_default();
            lines.push(format!(
                "   A reply that falls short goes back, up to {rounds} more round{}{example}",
                if rounds > 1 { "s" } else { "" }
            ));
        }
        return lines.join("\n");
    }
    if kind == "decide" {
        let cases = step["cases"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|one| format!("\"{}\"", one.as_str().unwrap_or_default()))
            .collect::<Vec<_>>()
            .join(", ");
        let judgement = if step
            .get("prompt")
            .is_some_and(|prompt| prompt.as_str().is_some_and(|prompt| !prompt.is_empty()))
        {
            " (your judgement)"
        } else {
            ""
        };
        return format!("Decide: {label} ({cases}){judgement}");
    }
    if kind == "computer" {
        let on = step["on"].as_str().unwrap_or_default();
        let mut lines = vec![format!(
            "{fork}Computer {}: {label}{}",
            computer_place(on),
            args_used(step, args)
        )];
        for action in step["actions"].as_array().into_iter().flatten() {
            lines.push(format!(
                "   - {}",
                crate::skill_burger::runner::action_line(action, on)
            ));
        }
        lines.push("   Find each target again before acting (app, window by title, then the element by its role, label and path); if one isn't there, look at the screen and do the rest yourself.".into());
        return lines.join("\n");
    }
    let place_name = match kind {
        "app" => crate::skill_burger::runner::app_label(step["app"].as_str().unwrap_or_default()),
        "ai" => "AI".into(),
        "shell" => "Command".into(),
        "file" => "File".into(),
        _ => "Browser".into(),
    };
    let text = step.to_string();
    let run = step["run"].as_str().unwrap_or_default();
    let detail: Vec<String> = args
        .iter()
        .filter(|(name, _)| {
            text.contains(&format!("\"$arg\":\"{name}\""))
                || (kind == "shell" && run.contains(&format!("OMB_ARG_{}", name.to_uppercase())))
        })
        .map(|(name, arg)| {
            let shown = arg["label"].as_str().unwrap_or(name);
            match arg.get("default") {
                Some(default) => format!("{shown}: {name}, default {default}"),
                None => format!("{shown}: {name}"),
            }
        })
        .collect();
    let what = match kind {
        "shell" => format!(
            " `{}`",
            js_slice(run.split('\n').next().unwrap_or_default(), 120)
        ),
        "app" => format!(" ({})", step["tool"].as_str().unwrap_or_default()),
        _ => String::new(),
    };
    let place = step["where"]
        .as_str()
        .and_then(|place| PLACE_WORDS.iter().find(|(key, _)| *key == place))
        .filter(|(key, _)| !(kind == "browser" && *key == "browser"))
        .map(|(_, words)| format!(" {words}"))
        .unwrap_or_default();
    let done = step["check"]["says"]
        .as_str()
        .map(|says| format!(" (done when: {})", js_slice(&spaced(says), 200)))
        .unwrap_or_default();
    let detail = if detail.is_empty() {
        String::new()
    } else {
        format!(" ({})", detail.join("; "))
    };
    let judgement = if kind == "ai" {
        " (your judgement)"
    } else {
        ""
    };
    format!("{fork}{place_name}{place}: {label}{what}{detail}{judgement}{done}")
}

/// `renderWorkflowSkillMd`: SKILL.md for a saved burger, the steps in words.
pub fn render_skill_md(name: &str, workflow: &Value) -> String {
    let summary = workflow["summary"].as_str().unwrap_or_default();
    let title = summary.trim_end_matches(['.', '!', '?']);
    let args = workflow["args"].as_object().cloned().unwrap_or_default();
    let scalar = Value::String(crate::js_data::trim(&spaced(summary)).to_owned()).to_string();
    let mut lines = vec![
        "---".to_owned(),
        format!("name: {name}"),
        format!("description: {scalar}"),
        format!("tags: {WORKFLOW_TAG}"),
        "---".to_owned(),
        String::new(),
        format!("# {title}"),
        String::new(),
        format!(
            "A workflow saved from a run in chat. Run it with the run_workflow tool (name \"{name}\"), putting values from the request in its args. Where that tool isn't available, do these steps in order with the values in {WORKFLOW_FILE} beside this file; a step marked as your judgement is yours to do well, the rest repeat exactly."
        ),
        String::new(),
    ];
    for (index, step) in workflow["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        lines.push(format!("{}. {}", index + 1, step_line(step, &args)));
    }
    lines.push(String::new());
    lines.join("\n")
}

const STEP_KINDS: &str = "Invalid discriminator value. Expected 'shell' | 'app' | 'browser' | 'file' | 'ai' | 'delegate' | 'computer' | 'decide'";

/// The zod type name of a value, as its messages say it.
pub fn zod_type(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

/// zod's message for a string field that is missing, of another type, or of the wrong length.
pub fn zod_string_issue(value: Option<&Value>, min: usize, max: usize) -> Option<String> {
    match value {
        Some(Value::String(text)) => {
            let length = js_len(text);
            if length < min {
                Some(format!(
                    "Too small: expected string to have >={min} characters"
                ))
            } else if length > max {
                Some(format!(
                    "Too big: expected string to have <={max} characters"
                ))
            } else {
                None
            }
        }
        other => Some(format!(
            "Invalid input: expected string, received {}",
            zod_type(other)
        )),
    }
}

/// zod's message for keys an object does not take.
pub fn zod_unknown_keys(object: &Map<String, Value>, known: &[&str]) -> Option<String> {
    let unknown: Vec<String> = object
        .keys()
        .filter(|key| !known.contains(&key.as_str()))
        .map(|key| Value::String(key.clone()).to_string())
        .collect();
    match unknown.len() {
        0 => None,
        1 => Some(format!("Unrecognized key: {}", unknown[0])),
        _ => Some(format!("Unrecognized keys: {}", unknown.join(", "))),
    }
}

/// The message of the first issue `workflowStepSchema` finds in `value`, for one it refuses.
pub fn step_issue(value: &Value) -> String {
    let Some(object) = value.as_object() else {
        return STEP_KINDS.into();
    };
    let kind = object
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let (required, own): (&[(&str, &str)], &[&str]) = match kind {
        "shell" => (&[("run", "string")], &["run", "cwd", "stdin"]),
        "app" => (
            &[("app", "string"), ("tool", "string"), ("args", "object")],
            &["app", "tool", "args", "account"],
        ),
        "browser" => (&[("action", "open"), ("url", "union")], &["action", "url"]),
        "file" => (
            &[("path", "string"), ("content", "union")],
            &["path", "content"],
        ),
        "ai" => (
            &[("deterministic", "false"), ("prompt", "string")],
            &["deterministic", "prompt", "input", "example"],
        ),
        "delegate" => (&[("tasks", "array")], &["tasks", "consult", "review"]),
        "computer" => (&[("on", "on"), ("actions", "array")], &["on", "actions"]),
        "decide" => (
            &[("cases", "array")],
            &["cases", "rules", "otherwise", "prompt", "input"],
        ),
        _ => return STEP_KINDS.into(),
    };
    if let Some(issue) = zod_string_issue(object.get("label"), 1, 120) {
        return issue;
    }
    for (key, expected) in required {
        let value = object.get(*key);
        let issue = match *expected {
            "string" => zod_string_issue(value, 1, usize::MAX).filter(|_| {
                !value.is_some_and(Value::is_string)
                    || value.and_then(Value::as_str).is_some_and(str::is_empty)
            }),
            "object" => (!value.is_some_and(Value::is_object)).then(|| {
                format!(
                    "Invalid input: expected record, received {}",
                    zod_type(value)
                )
            }),
            "array" => (!value.is_some_and(Value::is_array)).then(|| {
                format!(
                    "Invalid input: expected array, received {}",
                    zod_type(value)
                )
            }),
            "open" => (value.and_then(Value::as_str) != Some("open"))
                .then(|| "Invalid input: expected \"open\"".to_owned()),
            "false" => (value != Some(&Value::Bool(false)))
                .then(|| "Invalid input: expected false".to_owned()),
            "on" => (!value
                .and_then(Value::as_str)
                .is_some_and(|on| ["yourComputer", "localVm", "cloud"].contains(&on)))
            .then(|| {
                "Invalid option: expected one of \"yourComputer\"|\"localVm\"|\"cloud\"".to_owned()
            }),
            _ => value.is_none().then(|| "Invalid input".to_owned()),
        };
        if let Some(issue) = issue {
            return issue;
        }
    }
    let mut known = vec!["id", "label", "when", "timeoutMs", "check", "where", "kind"];
    known.extend_from_slice(own);
    zod_unknown_keys(object, &known).unwrap_or_else(|| "Invalid input".into())
}
