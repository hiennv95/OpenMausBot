//! `shared/skill-burger/format.ts` of pinned Node: a saved Skill Burger's `workflow.json`, checked and put in the key order
//! pinned Node's schema gives it, since its revision hashes that text.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::data::js_len;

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

/// `computerActionProblem`: whether an action can be found again in its place.
fn computer_action_problem(action: &Map<String, Value>, on: &str) -> bool {
    let tool = action["tool"].as_str().unwrap_or_default();
    let has = |key: &str| action.contains_key(key);
    let pointer = ["click", "double_click", "right_click", "scroll", "drag"].contains(&tool);
    if ["type_text", "set_value"].contains(&tool) && !has("text") {
        return true;
    }
    if (tool == "press_key" && !has("key"))
        || (tool == "hotkey" && !has("keys"))
        || (tool == "drag" && (!has("point") || !has("to")))
        || (tool == "scroll" && !has("direction"))
    {
        return true;
    }
    if on == "cloud" {
        if has("app") || has("window") || has("element") || has("menuPath") {
            return true;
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
            return true;
        }
        return pointer && (!has("point") || !has("screen"));
    }
    let app = &action.get("app");
    if !app.is_some_and(|app| app.get("bundleId").is_some() || app.get("name").is_some()) {
        return true;
    }
    if tool == "invoke_menu" && (!has("menuPath") || !has("window")) {
        return true;
    }
    if has("element") && !has("window") {
        return true;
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
        return true;
    }
    if pointer && !has("element") && !has("point") {
        return true;
    }
    ["press_key", "hotkey"].contains(&tool) && !has("element") && !has("window")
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
    let object = value
        .as_object()
        .filter(|object| only(object, &["version", "summary", "args", "steps"]))?;
    let mut out = Map::new();
    need(&mut out, object, "version", |version| {
        (version.as_f64() == Some(1.0)).then(|| version.clone())
    })?;
    need(&mut out, object, "summary", |summary| {
        text_between(summary, 1, 160)
    })?;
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
    })?;
    need(&mut out, object, "steps", |steps| {
        let steps = steps
            .as_array()
            .filter(|steps| (1..=MAX_STEPS).contains(&steps.len()))?;
        steps
            .iter()
            .map(step)
            .collect::<Option<Vec<_>>>()
            .map(Value::Array)
    })?;
    let steps = out["steps"].as_array()?.clone();
    let mut seen: Vec<&Value> = Vec::new();
    for step in &steps {
        let id = step["id"].as_str()?;
        if seen.iter().any(|other| other["id"] == id) {
            return None;
        }
        if step["kind"] == "decide"
            && step
                .get("rules")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
            && step.get("prompt").is_none()
        {
            return None;
        }
        if step["kind"] == "computer" {
            let on = step["on"].as_str().unwrap_or_default();
            if step["actions"].as_array()?.iter().any(|action| {
                action
                    .as_object()
                    .is_none_or(|action| computer_action_problem(action, on))
            }) {
                return None;
            }
        }
        if let Some((decide, case)) = case_of(step) {
            let earlier = seen
                .iter()
                .rev()
                .find(|other| other["id"] == decide.as_str())?;
            if earlier["kind"] != "decide"
                || !earlier["cases"]
                    .as_array()?
                    .iter()
                    .any(|one| one == case.as_str())
            {
                return None;
            }
        }
        seen.push(step);
    }
    Some(Value::Object(out))
}
