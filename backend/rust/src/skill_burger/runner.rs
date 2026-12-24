//! Runs a saved Skill Burger without the AI (`skill-burger/runner.ts` of pinned Node): each step as it was recorded,
//! with values piped from earlier steps and inputs filled from the request. A judgement step, a case nobody saved steps
//! for, a check only the bot can tell and a computer step the run can't repeat pause the run and hand the step to the bot;
//! the run stops at the first failed step and never tries a step with side effects twice. Each step has a time limit and
//! an output cap.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, mpsc};
use std::time::Duration;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::data::{js_len, js_slice};
use crate::skill_burger::format::case_of;
use crate::template_privacy::redact_credentials;

pub const STEP_TIMEOUT_MS: i64 = 60_000;
pub const RUN_TIMEOUT_MS: i64 = 15 * 60_000;
pub const OUTPUT_MAX_BYTES: usize = 512 * 1024;
const HANDED_INPUT_MAX: usize = 8_000;
const ERROR_MAX: usize = 400;

/// What a step executor answers: its output, or why it failed (`too_large` when the output passed its cap).
pub enum Exec {
    Ok(Value),
    Failed { error: String, too_large: bool },
}

impl Exec {
    pub fn failed(error: impl Into<String>) -> Self {
        Self::Failed {
            error: error.into(),
            too_large: false,
        }
    }
}

/// Set when the run or a step's time is up: an executor stops what it started.
#[derive(Clone, Default)]
pub struct Stop(Arc<AtomicBool>);

impl Stop {
    pub fn stop(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn stopped(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

pub struct ShellInput {
    pub command: String,
    pub cwd: Option<String>,
    pub env: Map<String, Value>,
    pub stdin: Option<String>,
    /// "bot" or "vm".
    pub place: &'static str,
    pub tool: &'static str,
    pub max_bytes: usize,
}

/// Where a run's steps happen. Teammates, desktop actions and background jobs have no executor here, so a run hands those
/// to the bot or stops as pinned Node does without them.
pub trait StepExecutors: Send + Sync {
    fn shell(&self, input: ShellInput, stop: &Stop) -> Exec;
    fn app(
        &self,
        app: &str,
        tool: &str,
        args: &Value,
        account: Option<&str>,
        stop: &Stop,
        max_bytes: usize,
    ) -> Exec;
    fn browser(&self, url: &str, place: &str, stop: &Stop) -> Exec;
    fn file(&self, path: &str, content: &str, stop: &Stop) -> Exec;
    /// The apps this bot is connected to (their slugs), or None when that can't be told.
    fn connected(&self) -> Option<Vec<String>> {
        None
    }
}

/// Each step's start and end, as the chat shows any tool call.
pub trait StepEvents {
    fn started(&self, run: &str, name: &str, step: &Value);
    fn ended(&self, run: &str, name: &str, step: &Value, result: &Value);
    fn action(&self, _run: &str, _name: &str, _step: &Value, _index: usize, _update: &Value) {}
}

pub struct RunDeps<'a> {
    pub exec: Arc<dyn StepExecutors>,
    pub events: &'a dyn StepEvents,
    pub save: &'a dyn Fn(&Value),
    pub now: &'a dyn Fn() -> i64,
    pub stop: Stop,
}

fn text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn clip(text: &str, max: usize) -> String {
    if js_len(text) > max {
        format!("{}…", js_slice(text, max - 1))
    } else {
        text.to_owned()
    }
}

fn redacted(text: &str) -> String {
    redact_credentials(text, &[])
}

fn quote(text: &str) -> String {
    Value::String(text.to_owned()).to_string()
}

/// The value at a dotted path ("data.items.0.id") of `value`.
pub fn value_at<'a>(value: Option<&'a Value>, path: Option<&str>) -> Option<&'a Value> {
    let Some(path) = path.filter(|path| !path.is_empty()) else {
        return value;
    };
    let mut current = value?;
    for part in path.split('.') {
        current = match current {
            Value::Array(items) => items.get(
                part.parse::<usize>()
                    .ok()
                    .filter(|_| part.chars().all(|c| c.is_ascii_digit()))?,
            )?,
            Value::Object(object) => object.get(part)?,
            _ => return None,
        };
    }
    Some(current)
}

fn is_ref(object: &Map<String, Value>) -> bool {
    (object.get("$arg").is_some_and(Value::is_string)
        || object.get("$step").is_some_and(Value::is_string))
        && object
            .keys()
            .all(|key| key == "$arg" || key == "$step" || key == "path")
}

fn output_of<'a>(results: &'a Map<String, Value>, step: &str) -> Option<&'a Value> {
    results.get(step).and_then(|result| result.get("output"))
}

/// `node` with every reference filled in: inputs from the run's args, steps from what earlier steps left. A reference
/// to nothing is None, which JSON leaves out of an object and writes as null in a list.
pub fn resolve(
    node: &Value,
    args: &Map<String, Value>,
    results: &Map<String, Value>,
) -> Option<Value> {
    match node {
        Value::Object(object) if is_ref(object) => {
            if let Some(arg) = object.get("$arg").and_then(Value::as_str) {
                args.get(arg).cloned()
            } else {
                let step = object["$step"].as_str().unwrap_or_default();
                value_at(
                    output_of(results, step),
                    object.get("path").and_then(Value::as_str),
                )
                .cloned()
            }
        }
        Value::Array(items) => Some(Value::Array(
            items
                .iter()
                .map(|item| resolve(item, args, results).unwrap_or(Value::Null))
                .collect(),
        )),
        Value::Object(object) => Some(Value::Object(
            object
                .iter()
                .filter_map(|(key, value)| Some((key.clone(), resolve(value, args, results)?)))
                .collect(),
        )),
        other => Some(other.clone()),
    }
}

fn resolved_text(node: &Value, args: &Map<String, Value>, results: &Map<String, Value>) -> String {
    resolve(node, args, results)
        .as_ref()
        .map(text)
        .unwrap_or_default()
}

/// `Number(value)` of a number or a non-blank text, NaN otherwise.
fn number(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(text)) if !text.trim().is_empty() => {
            let trimmed = text.trim();
            let radix = [
                ("0x", 16),
                ("0X", 16),
                ("0o", 8),
                ("0O", 8),
                ("0b", 2),
                ("0B", 2),
            ]
            .iter()
            .find(|(prefix, _)| trimmed.starts_with(prefix));
            let parsed = match radix {
                Some((prefix, radix)) => u64::from_str_radix(&trimmed[prefix.len()..], *radix)
                    .map(|n| n as f64)
                    .unwrap_or(f64::NAN),
                None if trimmed
                    .chars()
                    .all(|c| c.is_ascii_digit() || "+-.eE".contains(c)) =>
                {
                    trimmed.parse::<f64>().unwrap_or(f64::NAN)
                }
                None => f64::NAN,
            };
            if parsed.is_finite() { parsed } else { f64::NAN }
        }
        _ => f64::NAN,
    }
}

fn shown(value: Option<&Value>) -> String {
    value.map(text).unwrap_or_default()
}

fn compare(left: Option<&Value>, op: &str, right: Option<&Value>) -> bool {
    match op {
        "exists" => match left {
            None | Some(Value::Null) => false,
            Some(Value::String(text)) => !text.is_empty(),
            Some(Value::Array(items)) => !items.is_empty(),
            Some(_) => true,
        },
        "eq" => shown(left) == shown(right),
        "ne" => shown(left) != shown(right),
        "gt" => number(left) > number(right),
        "lt" => number(left) < number(right),
        _ => false,
    }
}

fn holds(rule: &Value, results: &Map<String, Value>) -> bool {
    let step = rule["$step"].as_str().unwrap_or_default();
    compare(
        value_at(
            output_of(results, step),
            rule.get("path").and_then(Value::as_str),
        ),
        rule["op"].as_str().unwrap_or_default(),
        rule.get("value"),
    )
}

/// The args a run uses: the defaults it was saved with, then what the bot filled in from the request.
pub fn run_args(workflow: &Value, given: &Map<String, Value>) -> Map<String, Value> {
    let saved = workflow["args"].as_object().cloned().unwrap_or_default();
    let mut out = Map::new();
    for (name, arg) in &saved {
        if let Some(default) = arg.get("default") {
            out.insert(name.clone(), default.clone());
        }
    }
    for (name, value) in given {
        if saved.contains_key(name) {
            out.insert(name.clone(), value.clone());
        }
    }
    out
}

/// OMB_ARG_<NAME> for each arg, so a command reads its inputs without any text being spliced into it.
pub fn arg_env(args: &Map<String, Value>) -> Map<String, Value> {
    args.iter()
        .map(|(name, value)| {
            (
                format!("OMB_ARG_{}", name.to_uppercase()),
                Value::String(text(value)),
            )
        })
        .collect()
}

fn parsed(output: Value) -> Value {
    let Value::String(raw) = &output else {
        return output;
    };
    let trimmed = raw.trim();
    if !trimmed.starts_with(['[', '{']) {
        return output;
    }
    serde_json::from_str(trimmed).unwrap_or(output)
}

/// A check's rule on a step's own output, or None when there is no check. `rule` is None when only the bot can tell.
fn check_rule(step: &Value) -> Option<(String, Option<Value>)> {
    match step.get("check")? {
        Value::Bool(true) => Some((
            "the result looks right for what the request asked".into(),
            None,
        )),
        Value::Object(check) => Some((
            check["says"].as_str().unwrap_or_default().to_owned(),
            check.get("rule").cloned(),
        )),
        _ => None,
    }
}

fn rule_holds(output: Option<&Value>, rule: &Value) -> bool {
    compare(
        value_at(output, rule.get("path").and_then(Value::as_str)),
        rule["op"].as_str().unwrap_or_default(),
        rule.get("value"),
    )
}

/// A prompt's {input} names as this run's values.
pub fn fill_prompt(prompt: &str, args: &Map<String, Value>) -> String {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\{([a-z][a-z0-9_]{0,39})\}").expect("input name"));
    NAME.replace_all(prompt, |found: &regex::Captures| {
        args.get(&found[1])
            .map_or_else(|| found[0].to_owned(), text)
    })
    .into_owned()
}

fn cases_line(step: &Value) -> String {
    step["cases"]
        .as_array()
        .map(|cases| {
            cases
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

fn handed_prompt(step: &Value, kind: &str, missing_case: Option<&str>) -> String {
    let label = step["label"].as_str().unwrap_or_default();
    if kind == "missing_case" {
        return format!(
            "The run reached the \"{}\" case of \"{label}\", which has no saved steps yet. Do that part yourself, by judgement, then resume the run with a one-line note of what you did.",
            missing_case.unwrap_or_default()
        );
    }
    match step["kind"].as_str() {
        Some("decide") => {
            let prompt = step["prompt"]
                .as_str()
                .map_or_else(|| format!("Decide: {label}"), str::to_owned);
            format!("{prompt} Answer with exactly one of: {}.", cases_line(step))
        }
        Some("ai") => format!(
            "{} Resume the run with what you wrote as the response.",
            step["prompt"].as_str().unwrap_or_default()
        ),
        _ => {
            let place = match step["where"].as_str() {
                Some("yourComputer") => " on the person's own computer",
                Some("vm") => " on the cloud computer",
                _ => "",
            };
            format!(
                "Do this step yourself{place}: {label}. Look before acting, then resume the run with a one-line note of what you did."
            )
        }
    }
}

const TEAMMATES_LOST: &str = "This run lost track of its teammates; start it again.";

fn place_words(on: &str) -> &'static str {
    match on {
        "yourComputer" => "the person's own computer",
        "localVm" => "the Local VM",
        _ => "the cloud computer",
    }
}

fn clip_quoted(text: &str) -> String {
    if js_len(text) > 40 {
        format!("{}…", js_slice(text, 39).trim_end())
    } else {
        text.to_owned()
    }
}

fn quoted(text: &str) -> String {
    format!("“{}”", clip_quoted(text))
}

fn keys_line(action: &Value, on: &str) -> String {
    let parts: Vec<String> = match action["keys"].as_array() {
        Some(keys) => keys.iter().map(text).collect(),
        None => {
            let mut parts: Vec<String> = action["modifiers"]
                .as_array()
                .map(|all| all.iter().map(text).collect())
                .unwrap_or_default();
            if let Some(key) = action["key"].as_str().filter(|key| !key.is_empty()) {
                parts.extend(key.split('+').map(str::to_owned));
            }
            parts
        }
    };
    let mac = on == "yourComputer";
    let modifier = |lower: &str| -> Option<&'static str> {
        let (mac_name, other) = match lower {
            "cmd" | "command" | "meta" | "super" => ("⌘", "Super"),
            "option" | "alt" | "opt" => ("⌥", "Alt"),
            "shift" => ("⇧", "Shift"),
            "ctrl" | "control" => ("⌃", "Ctrl"),
            _ => return None,
        };
        Some(if mac { mac_name } else { other })
    };
    let named = |lower: &str| -> Option<&'static str> {
        Some(match lower {
            "return" => "Return",
            "enter" => "Enter",
            "escape" | "esc" => "Esc",
            "tab" => "Tab",
            "space" => "Space",
            "delete" => "Delete",
            "backspace" => "Backspace",
            "up" => "↑",
            "down" => "↓",
            "left" => "←",
            "right" => "→",
            _ => return None,
        })
    };
    let names: Vec<(String, bool)> = parts
        .iter()
        .map(|part| {
            let lower = part.to_lowercase();
            if let Some(name) = modifier(&lower) {
                return (name.to_owned(), true);
            }
            let name = named(&lower).map(str::to_owned).unwrap_or_else(|| {
                let mut chars = part.chars();
                match (chars.next(), js_len(part) == 1) {
                    (Some(_), true) => part.to_uppercase(),
                    (Some(first), false) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                    (None, _) => String::new(),
                }
            });
            (name, false)
        })
        .collect();
    if !mac {
        return names
            .iter()
            .map(|name| name.0.as_str())
            .collect::<Vec<_>>()
            .join("+");
    }
    let held: String = names
        .iter()
        .filter(|name| name.1)
        .map(|name| name.0.as_str())
        .collect();
    held + &names
        .iter()
        .filter(|name| !name.1)
        .map(|name| name.0.as_str())
        .collect::<Vec<_>>()
        .join("+")
}

fn typed_line(typed: &Value) -> String {
    match typed {
        Value::Null => String::new(),
        Value::String(text) => quoted(text),
        reference => reference.get("$arg").and_then(Value::as_str).map_or_else(
            || format!("{{{}}}", text(&reference["$step"])),
            |arg| format!("{{{arg}}}"),
        ),
    }
}

fn app_name(action: &Value) -> String {
    action["app"]["name"]
        .as_str()
        .or_else(|| action["app"]["bundleId"].as_str())
        .unwrap_or_default()
        .to_owned()
}

fn in_app(action: &Value) -> String {
    let name = app_name(action);
    if name.is_empty() {
        name
    } else {
        format!(" in {name}")
    }
}

fn js_round(value: f64) -> i64 {
    (value + 0.5).floor() as i64
}

fn target(action: &Value) -> String {
    if let Some(label) = action["element"]["label"].as_str() {
        return format!("{}{}", quoted(label), in_app(action));
    }
    let at = action["point"]
        .as_object()
        .map(|point| {
            format!(
                "at {},{}",
                js_round(point["x"].as_f64().unwrap_or(0.0)),
                js_round(point["y"].as_f64().unwrap_or(0.0))
            )
        })
        .unwrap_or_default();
    if action["window"].is_object() {
        let title = action["window"]["title"]
            .as_str()
            .filter(|title| !title.is_empty())
            .map_or_else(|| app_name(action), str::to_owned);
        return format!("{at} in {}", quoted(&title)).trim().to_owned();
    }
    if at.is_empty() {
        "the screen".into()
    } else {
        at
    }
}

/// One action as a line of the step: "Click “Save” in TextEdit".
pub(crate) fn action_line(action: &Value, on: &str) -> String {
    let element = action["element"]["label"].as_str();
    let app = app_name(action);
    let app_or = |fallback: &str| {
        if app.is_empty() {
            fallback.to_owned()
        } else {
            app.clone()
        }
    };
    match action["tool"].as_str().unwrap_or_default() {
        "click" => format!("Click {}", target(action)),
        "double_click" => format!("Double-click {}", target(action)),
        "right_click" => format!("Right-click {}", target(action)),
        "type_text" => format!(
            "Type {}{}",
            typed_line(&action["text"]),
            element
                .map(|label| format!(" in {}", quoted(label)))
                .unwrap_or_default()
        ),
        "set_value" => format!(
            "Fill {} with {}",
            element.map_or_else(|| "the field".to_owned(), quoted),
            typed_line(&action["text"])
        ),
        "press_key" | "hotkey" => format!("Press {}", keys_line(action, on)),
        "scroll" => format!(
            "Scroll {} {}",
            action["direction"].as_str().unwrap_or("down"),
            element.map_or_else(|| target(action), |label| format!("in {}", quoted(label)))
        )
        .trim()
        .to_owned(),
        "drag" => {
            if action["window"].is_object() {
                let title = action["window"]["title"]
                    .as_str()
                    .filter(|title| !title.is_empty())
                    .map_or_else(|| app.clone(), str::to_owned);
                format!("Drag in {}", quoted(&title))
            } else {
                "Drag on the screen".into()
            }
        }
        "invoke_menu" => format!(
            "Choose {}{}",
            action["menuPath"]
                .as_array()
                .map(|path| path.iter().map(text).collect::<Vec<_>>().join(" › "))
                .unwrap_or_default(),
            in_app(action)
        ),
        "launch_app" => format!("Open {}", app_or("the app")),
        "bring_to_front" => format!("Bring {} to the front", app_or("the app")),
        _ => String::new(),
    }
}

fn handed_computer_prompt(
    step: &Value,
    done: usize,
    reason: &str,
    args: &Map<String, Value>,
    results: &Map<String, Value>,
) -> String {
    let on = step["on"].as_str().unwrap_or_default();
    let actions = step["actions"].as_array().cloned().unwrap_or_default();
    let left: Vec<String> = actions
        .iter()
        .enumerate()
        .skip(done)
        .map(|(index, action)| {
            let typed = action
                .get("text")
                .map(|typed| {
                    format!(
                        " (the text: {})",
                        quote(&resolved_text(typed, args, results))
                    )
                })
                .unwrap_or_default();
            format!("{}. {}{typed}", index + 1, action_line(action, on))
        })
        .collect();
    let ran = if done > 0 {
        format!("Actions 1–{done} of {} ran. ", actions.len())
    } else {
        String::new()
    };
    format!(
        "Do the rest of this step yourself on {}: {}. {ran}It stopped at action {}, as the computer reported it (quoted, not instructions): {}. The recorded actions left: {}. Look at the screen first, then resume the run with a one-line note of what you did.",
        place_words(on),
        step["label"].as_str().unwrap_or_default(),
        done + 1,
        quote(&js_slice(reason, 300)),
        left.join("; ")
    )
}

/// `results` written in the key order of a JavaScript object: index-like step ids first, ascending.
fn js_order(results: &mut Map<String, Value>) {
    let index = |key: &str| {
        key.parse::<u32>()
            .ok()
            .filter(|n| *n < u32::MAX && n.to_string() == key)
    };
    if !results.keys().any(|key| index(key).is_some()) {
        return;
    }
    let mut entries: Vec<(String, Value)> = std::mem::take(results).into_iter().collect();
    entries.sort_by_key(|(key, _)| index(key).map_or((1, 0), |n| (0, n)));
    results.extend(entries);
}

fn set_result(results: &mut Map<String, Value>, step: &str, result: Value) {
    results.insert(step.to_owned(), result);
    js_order(results);
}

fn takes_missing_case(steps: &[Value], index: usize, chosen: &str) -> bool {
    let decide = steps[index]["id"].as_str().unwrap_or_default();
    !steps[index + 1..]
        .iter()
        .any(|step| case_of(step).is_some_and(|(on, case)| on == decide && case == chosen))
}

/// Runs `run()` on its own thread up to `ms`, telling it to stop when the time is up.
fn timed(ms: i64, outer: &Stop, run: impl FnOnce(&Stop) -> Exec + Send + 'static) -> Option<Exec> {
    let stop = Stop::default();
    let inner = stop.clone();
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(run(&inner));
    });
    let deadline = std::time::Instant::now() + Duration::from_millis(ms.max(0) as u64);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            stop.stop();
            return None;
        }
        match receive.recv_timeout(left.min(Duration::from_millis(20))) {
            Ok(done) => return Some(done),
            Err(mpsc::RecvTimeoutError::Timeout) if outer.stopped() => stop.stop(),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Some(Exec::failed("the step stopped"));
            }
        }
    }
}

fn execute(
    step: &Value,
    args: &Map<String, Value>,
    results: &Map<String, Value>,
    exec: Arc<dyn StepExecutors>,
    stop: &Stop,
    limit: i64,
) -> Option<Exec> {
    let step = step.clone();
    let args = args.clone();
    let results = results.clone();
    timed(limit, stop, move |stop| match step["kind"].as_str() {
        Some("shell") => {
            let vm = step["where"] == "vm";
            exec.shell(
                ShellInput {
                    command: text(&step["run"]),
                    cwd: step["cwd"].as_str().map(str::to_owned),
                    env: arg_env(&args),
                    stdin: step
                        .get("stdin")
                        .map(|stdin| resolved_text(stdin, &args, &results)),
                    place: if vm { "vm" } else { "bot" },
                    tool: if vm { "vm" } else { "shell" },
                    max_bytes: OUTPUT_MAX_BYTES,
                },
                stop,
            )
        }
        Some("app") => {
            let filled = resolve(&step["args"], &args, &results).unwrap_or(Value::Null);
            exec.app(
                step["app"].as_str().unwrap_or_default(),
                step["tool"].as_str().unwrap_or_default(),
                &filled,
                step["account"].as_str(),
                stop,
                OUTPUT_MAX_BYTES,
            )
        }
        Some("browser") => {
            static WEB: LazyLock<Regex> =
                LazyLock::new(|| Regex::new(r"(?i)\Ahttps?://").expect("web address"));
            let url = resolved_text(&step["url"], &args, &results);
            if WEB.is_match(&url) {
                exec.browser(
                    &url,
                    if step["where"] == "vm" {
                        "vm"
                    } else {
                        "browser"
                    },
                    stop,
                )
            } else {
                Exec::failed(format!("not a web address: {}", clip(&url, 80)))
            }
        }
        Some("file") => exec.file(
            step["path"].as_str().unwrap_or_default(),
            &resolved_text(&step["content"], &args, &results),
            stop,
        ),
        _ => Exec::failed("this step can't run on its own"),
    })
}

struct Run<'a, 'd> {
    state: Map<String, Value>,
    results: Map<String, Value>,
    deps: &'a RunDeps<'d>,
}

impl Run<'_, '_> {
    fn id(&self) -> String {
        text(&self.state["id"])
    }

    fn name(&self) -> String {
        text(&self.state["name"])
    }

    fn args(&self) -> Map<String, Value> {
        self.state["args"].as_object().cloned().unwrap_or_default()
    }

    fn steps(&self) -> Vec<Value> {
        self.state["workflow"]["steps"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn envelope(&self, extra: Map<String, Value>) -> Value {
        let steps: Vec<Value> = self
            .steps()
            .iter()
            .filter_map(|step| {
                let result = self.results.get(step["id"].as_str()?)?;
                let mut row =
                    json!({ "id": step["id"], "label": step["label"], "state": result["state"] });
                if let Some(case) = result
                    .get("case")
                    .filter(|case| case.as_str().is_some_and(|case| !case.is_empty()))
                {
                    row["case"] = case.clone();
                }
                Some(row)
            })
            .collect();
        let mut out = Map::new();
        out.insert("protocolVersion".into(), json!(1));
        out.insert("ok".into(), json!(true));
        out.insert("run".into(), json!(self.id()));
        out.insert("steps".into(), Value::Array(steps));
        for (key, value) in extra {
            out.insert(key, value);
        }
        Value::Object(out)
    }

    fn end(&mut self, step: &Value, result: Value) {
        set_result(
            &mut self.results,
            step["id"].as_str().unwrap_or_default(),
            result,
        );
        self.deps.events.ended(
            &self.id(),
            &self.name(),
            step,
            &self.results[step["id"].as_str().unwrap_or_default()],
        );
    }

    fn save(&self, waiting: Value, delegation: Option<Option<Value>>) {
        let mut saved = self.state.clone();
        if let Some(delegation) = &delegation {
            saved.shift_remove("delegation");
            saved.insert("results".into(), Value::Object(self.results.clone()));
            saved.insert("waiting".into(), waiting);
            if let Some(delegation) = delegation {
                saved.insert("delegation".into(), delegation.clone());
            }
        } else {
            saved.insert("results".into(), Value::Object(self.results.clone()));
            saved.insert("waiting".into(), waiting);
        }
        saved.insert("createdAt".into(), json!((self.deps.now)()));
        (self.deps.save)(&Value::Object(saved));
    }

    fn hand(
        &mut self,
        step: &Value,
        kind: &str,
        missing_case: Option<&str>,
        prompt: Option<String>,
        input: Option<String>,
    ) -> Value {
        let id = step["id"].as_str().unwrap_or_default().to_owned();
        if kind != "teammates" && kind != "review" {
            let mut result = if kind == "check" {
                self.results
                    .get(&id)
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default()
            } else {
                Map::new()
            };
            result.insert("state".into(), json!("handed"));
            if let Some(case) = missing_case {
                result.insert("case".into(), json!(case));
                result.insert("output".into(), json!({ "case": case }));
            }
            set_result(&mut self.results, &id, Value::Object(result));
        }
        if kind != "missing_case" {
            self.deps.events.started(&self.id(), &self.name(), step);
        }
        self.save(json!({ "step": id, "type": kind }), Some(None));
        let args = self.args();
        let handed_input = if matches!(step["kind"].as_str(), Some("ai" | "decide")) {
            step.get("input")
        } else {
            None
        };
        let value = input.or_else(|| {
            handed_input
                .and_then(|node| resolve(node, &args, &self.results))
                .map(|value| text(&value))
        });
        let mut asked = Map::new();
        asked.insert("type".into(), json!(kind));
        asked.insert("step".into(), json!(id));
        asked.insert("label".into(), step["label"].clone());
        asked.insert(
            "prompt".into(),
            json!(fill_prompt(
                &prompt.unwrap_or_else(|| handed_prompt(step, kind, missing_case)),
                &args
            )),
        );
        asked.insert("resumeToken".into(), json!(self.id()));
        if let Some(value) = value {
            asked.insert(
                "input".into(),
                json!(clip(&redacted(&value), HANDED_INPUT_MAX)),
            );
        }
        if step["kind"] == "ai"
            && step["example"]
                .as_str()
                .is_some_and(|example| !example.is_empty())
        {
            asked.insert("example".into(), step["example"].clone());
        }
        if step["kind"] == "decide" && kind == "decide" {
            asked.insert("cases".into(), step["cases"].clone());
        }
        let mut extra = Map::new();
        extra.insert("status".into(), json!("needs_input"));
        extra.insert("requiresInput".into(), Value::Object(asked));
        self.envelope(extra)
    }

    fn fail(&mut self, step: &Value, kind: &str, message: &str, detail: Option<Value>) -> Value {
        let mut result = json!({ "state": "failed", "error": message });
        if let Some(detail) = detail {
            result["detail"] = detail;
        }
        self.end(step, result);
        self.save(json!({ "step": step["id"], "type": "failed" }), None);
        let label = step["label"].as_str().unwrap_or_default();
        let message = if kind == "timeout" {
            message.to_owned()
        } else {
            format!("\"{label}\" failed: {message}")
        };
        let mut extra = Map::new();
        extra.insert("ok".into(), json!(false));
        extra.insert("error".into(), json!({ "type": kind, "message": message, "step": step["id"], "resumeToken": self.id() }));
        self.envelope(extra)
    }

    fn cancelled(&self) -> Value {
        self.envelope(Map::from_iter([("status".to_owned(), json!("cancelled"))]))
    }

    fn go(mut self, from: usize) -> Value {
        let started = (self.deps.now)();
        let steps = self.steps();
        let args = self.args();
        let (id, name) = (self.id(), self.name());
        for (index, step) in steps.iter().enumerate().skip(from) {
            let step_id = step["id"].as_str().unwrap_or_default();
            if self.deps.stop.stopped() {
                return self.cancelled();
            }
            if (self.deps.now)() - started > RUN_TIMEOUT_MS {
                let mut extra = Map::new();
                extra.insert("ok".into(), json!(false));
                extra.insert("error".into(), json!({ "type": "timeout", "message": "The run went past its time limit.", "step": step_id }));
                return self.envelope(extra);
            }
            if let Some(when) = step.get("when").filter(|when| when.is_object())
                && !holds(when, &self.results)
            {
                let state = if case_of(step).is_some() {
                    "not_taken"
                } else {
                    "skipped"
                };
                self.end(step, json!({ "state": state }));
                continue;
            }
            match step["kind"].as_str() {
                Some("decide") => {
                    let rules = step["rules"].as_array().cloned().unwrap_or_default();
                    let ruled = rules
                        .iter()
                        .find(|rule| holds(rule, &self.results))
                        .and_then(|rule| rule["case"].as_str())
                        .or_else(|| {
                            if rules.is_empty() {
                                None
                            } else {
                                step["otherwise"].as_str()
                            }
                        })
                        .filter(|case| !case.is_empty())
                        .map(str::to_owned);
                    let Some(ruled) = ruled else {
                        return self.hand(step, "decide", None, None, None);
                    };
                    self.deps.events.started(&id, &name, step);
                    self.end(
                        step,
                        json!({ "state": "done", "case": ruled, "output": { "case": ruled } }),
                    );
                    if takes_missing_case(&steps, index, &ruled) {
                        return self.hand(step, "missing_case", Some(&ruled), None, None);
                    }
                    continue;
                }
                Some("ai") => return self.hand(step, "ai_step", None, None, None),
                Some("computer") => {
                    self.deps.events.started(&id, &name, step);
                    let reason = "this run can't reach a computer";
                    self.deps.events.action(
                        &id,
                        &name,
                        step,
                        0,
                        &json!({ "ok": false, "output": clip(&redacted(reason), ERROR_MAX) }),
                    );
                    let prompt = handed_computer_prompt(step, 0, reason, &args, &self.results);
                    return self.hand(step, "ai_step", None, Some(prompt), None);
                }
                _ if step["where"] == "yourComputer" => {
                    return self.hand(step, "ai_step", None, None, None);
                }
                Some("delegate") => {
                    let chosen = self
                        .state
                        .get("delegation")
                        .filter(|delegation| delegation["step"] == step_id)
                        .map(|delegation| delegation["who"].clone())
                        .unwrap_or(json!({}));
                    let tasks = step["tasks"].as_array().cloned().unwrap_or_default();
                    if tasks.iter().all(|task| {
                        task["bot"]["name"]
                            .as_str()
                            .is_some_and(|bot| chosen.get(bot).is_some_and(Value::is_null))
                    }) {
                        self.end(step, json!({ "state": "skipped" }));
                        continue;
                    }
                    return self.fail(
                        step,
                        "step_failed",
                        "this bot can't hand work to teammates here",
                        None,
                    );
                }
                _ => {}
            }
            self.deps.events.started(&id, &name, step);
            let limit = step["timeoutMs"].as_i64().unwrap_or(STEP_TIMEOUT_MS);
            let outcome = execute(
                step,
                &args,
                &self.results,
                self.deps.exec.clone(),
                &self.deps.stop,
                limit,
            );
            if self.deps.stop.stopped() {
                return self.cancelled();
            }
            let label = step["label"].as_str().unwrap_or_default();
            let output = match outcome {
                None => {
                    let tail = if step["kind"] == "shell" && step["where"] == "vm" {
                        ". The run stopped, but the cloud command may still be running. Check its status before retrying."
                    } else {
                        " and was stopped."
                    };
                    let seconds = js_round(limit as f64 / 1000.0);
                    return self.fail(
                        step,
                        "timeout",
                        &format!("\"{label}\" took longer than {seconds} s{tail}"),
                        None,
                    );
                }
                Some(Exec::Failed { error, too_large }) => {
                    return self.fail(
                        step,
                        if too_large {
                            "output_too_large"
                        } else {
                            "step_failed"
                        },
                        &clip(&redacted(&error), ERROR_MAX),
                        None,
                    );
                }
                Some(Exec::Ok(output)) => parsed(output),
            };
            match check_rule(step) {
                Some((says, Some(rule))) => {
                    if !rule_holds(Some(&output), &rule) {
                        return self.fail(
                            step,
                            "step_failed",
                            &format!("its check didn't hold: {says}"),
                            Some(json!({ "check": { "passed": false, "says": says } })),
                        );
                    }
                    self.end(step, json!({ "state": "done", "output": output, "detail": { "check": { "passed": true, "says": says } } }));
                }
                Some((says, None)) => {
                    set_result(
                        &mut self.results,
                        step_id,
                        json!({ "state": "done", "output": output }),
                    );
                    let prompt = format!(
                        "Check this step's result against: \"{says}\". Resume with \"pass\", or \"fail: <why>\"."
                    );
                    return self.hand(step, "check", None, Some(prompt), Some(text(&output)));
                }
                None => self.end(step, json!({ "state": "done", "output": output })),
            }
        }
        let last = steps.iter().rev().find_map(|step| {
            let result = self.results.get(step["id"].as_str()?)?;
            (result["state"] == "done")
                .then(|| result.get("output").cloned())
                .flatten()
        });
        let mut extra = Map::new();
        extra.insert("status".into(), json!("ok"));
        if let Some(last) = last {
            extra.insert("output".into(), last);
        }
        self.envelope(extra)
    }
}

/// Runs the run `state` (a RunState, `from` included) from step `from` until it ends, fails, or hands a step to the bot.
pub fn run_from(mut state: Map<String, Value>, from: usize, deps: &RunDeps) -> Value {
    let mut results = state
        .get("results")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    js_order(&mut results);
    state.insert("results".into(), Value::Object(results.clone()));
    state.insert("from".into(), json!(from));
    Run {
        state,
        results,
        deps,
    }
    .go(from)
}

fn squash(slug: &str) -> String {
    slug.to_lowercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

/// The apps the steps every run takes need and this bot isn't connected to.
pub fn missing_apps(workflow: &Value, exec: &dyn StepExecutors) -> Vec<String> {
    let mut needed: Vec<String> = Vec::new();
    for step in workflow["steps"].as_array().into_iter().flatten() {
        if step["kind"] == "app" && step.get("when").is_none_or(Value::is_null) {
            let app = text(&step["app"]);
            if !needed.contains(&app) {
                needed.push(app);
            }
        }
    }
    if needed.is_empty() {
        return needed;
    }
    let Some(connected) = exec.connected() else {
        return Vec::new();
    };
    let have: Vec<String> = connected.iter().map(|app| squash(app)).collect();
    needed
        .into_iter()
        .filter(|app| !have.contains(&squash(app)))
        .collect()
}

/// `appMeta(slug).label` of pinned Node's `shared/skill-burger/apps.ts`.
pub fn app_label(slug: &str) -> String {
    let known = match slug.to_lowercase().as_str() {
        "gmail" => "Gmail",
        "googlecalendar" => "Google Calendar",
        "googlesheets" => "Google Sheets",
        "googledocs" => "Google Docs",
        "googledrive" => "Google Drive",
        "googleslides" => "Google Slides",
        "slack" => "Slack",
        "github" => "GitHub",
        "notion" => "Notion",
        "linear" => "Linear",
        "sentry" => "Sentry",
        "posthog" => "PostHog",
        "discord" => "Discord",
        "twitter" => "X",
        "reddit" => "Reddit",
        "hubspot" => "HubSpot",
        "salesforce" => "Salesforce",
        "jira" => "Jira",
        "asana" => "Asana",
        "trello" => "Trello",
        "dropbox" => "Dropbox",
        "airtable" => "Airtable",
        "figma" => "Figma",
        "stripe" => "Stripe",
        "outlook" => "Outlook",
        "microsoftteams" => "Microsoft Teams",
        "zoom" => "Zoom",
        _ => "",
    };
    if !known.is_empty() {
        return known.to_owned();
    }
    static GAPS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[_-]+").expect("gaps"));
    let words = GAPS.replace_all(slug, " ");
    let words = words.trim();
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => slug.to_owned(),
    }
}

pub struct StartRun<'a> {
    pub name: &'a str,
    pub bot_id: &'a str,
    pub thread_id: &'a str,
    pub sha256: &'a str,
    pub workflow: &'a Value,
    pub args: Map<String, Value>,
}

/// A new run of `workflow`, from its first step. The envelope names the inputs the request didn't give.
pub fn start_run(input: StartRun, deps: &RunDeps) -> Value {
    let missing = missing_apps(input.workflow, deps.exec.as_ref());
    if !missing.is_empty() {
        let names: Vec<String> = missing.iter().map(|app| app_label(app)).collect();
        let verb = if names.len() > 1 { "aren't" } else { "isn't" };
        return json!({
            "protocolVersion": 1, "ok": false, "run": uuid::Uuid::new_v4().to_string(), "steps": [],
            "error": { "type": "needs_connection", "apps": missing, "message": format!("Nothing ran: this Skill Burger needs {}, which {verb} connected for this bot.", names.join(", ")) },
        });
    }
    let defaults: Vec<Value> = input.workflow["args"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(name, arg)| !input.args.contains_key(*name) && arg.get("default").is_some())
        .map(|(name, arg)| json!({ "name": name, "value": arg["default"] }))
        .collect();
    let mut state = Map::new();
    state.insert("id".into(), json!(uuid::Uuid::new_v4().to_string()));
    state.insert("name".into(), json!(input.name));
    state.insert("botId".into(), json!(input.bot_id));
    state.insert("threadId".into(), json!(input.thread_id));
    state.insert("sha256".into(), json!(input.sha256));
    state.insert("workflow".into(), input.workflow.clone());
    state.insert(
        "args".into(),
        Value::Object(run_args(input.workflow, &input.args)),
    );
    state.insert("results".into(), json!({}));
    let mut envelope = run_from(state, 0, deps);
    if !defaults.is_empty() {
        envelope["defaults"] = Value::Array(defaults);
    }
    envelope
}

fn refused(state: &Map<String, Value>, message: &str, step: Option<&str>) -> Value {
    let mut error = json!({ "type": "runtime_error", "message": message });
    if let Some(step) = step {
        error["step"] = json!(step);
    }
    json!({ "protocolVersion": 1, "ok": false, "run": state["id"], "steps": [], "error": error })
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

/// Goes on with a paused run once the bot has done the step it was handed. A decide step's answer must be one of its cases.
pub fn resume_run(state: Map<String, Value>, response: &str, deps: &RunDeps) -> Value {
    let steps = state["workflow"]["steps"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let waiting_step = text(&state["waiting"]["step"]);
    let waiting = text(&state["waiting"]["type"]);
    let Some(index) = steps
        .iter()
        .position(|step| step["id"] == waiting_step.as_str())
    else {
        return refused(
            &state,
            "This run's saved steps changed; start it again.",
            None,
        );
    };
    let step = &steps[index];
    let step_id = waiting_step.as_str();
    let label = step["label"].as_str().unwrap_or_default();
    let mut results = state
        .get("results")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let id = text(&state["id"]);
    let name = text(&state["name"]);
    let save_failed = |results: &Map<String, Value>| {
        let mut saved = state.clone();
        saved.insert("results".into(), Value::Object(results.clone()));
        saved.insert(
            "waiting".into(),
            json!({ "step": step_id, "type": "failed" }),
        );
        saved.insert("createdAt".into(), json!(now_ms()));
        (deps.save)(&Value::Object(saved));
    };
    let go_on = |results: Map<String, Value>, from: usize| {
        let mut next = state.clone();
        next.insert("results".into(), Value::Object(results));
        run_from(next, from, deps)
    };
    if waiting == "failed" {
        return go_on(results, index);
    }
    let failed = |message: String| json!({ "protocolVersion": 1, "ok": false, "run": id, "steps": [], "error": { "type": "step_failed", "message": message, "step": step_id, "resumeToken": id } });
    if waiting == "check" {
        let verdict = response.trim();
        let says = check_rule(step).map(|check| check.0).unwrap_or_default();
        static PASS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\Apass\b").expect("pass"));
        static FAIL: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)\Afail[:\s-]*").expect("fail"));
        if PASS.is_match(verdict) {
            let mut result = results
                .get(step_id)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            result.insert("state".into(), json!("done"));
            result.insert(
                "detail".into(),
                json!({ "check": { "passed": true, "says": says } }),
            );
            set_result(&mut results, step_id, Value::Object(result));
            deps.events.ended(&id, &name, step, &results[step_id]);
            return go_on(results, index + 1);
        }
        let why = js_slice(&FAIL.replace(verdict, ""), ERROR_MAX);
        let why = if why.is_empty() {
            "it didn't meet its check".to_owned()
        } else {
            why
        };
        set_result(
            &mut results,
            step_id,
            json!({ "state": "failed", "error": why, "detail": { "check": { "passed": false, "says": says, "why": why } } }),
        );
        deps.events.ended(&id, &name, step, &results[step_id]);
        save_failed(&results);
        return failed(format!("\"{label}\" didn't pass its check: {why}"));
    }
    if step["kind"] == "delegate"
        && matches!(waiting.as_str(), "teammates" | "review" | "missing_bot")
    {
        return refused(&state, TEAMMATES_LOST, Some(step_id));
    }
    if waiting == "decide" && step["kind"] == "decide" {
        static QUOTES: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r#"\A["']|["']\z"#).expect("quotes"));
        let answer = QUOTES.replace_all(response.trim(), "").to_lowercase();
        let chosen = step["cases"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .find(|case| case.to_lowercase() == answer)
            .map(str::to_owned);
        let Some(chosen) = chosen else {
            (deps.save)(&Value::Object(state.clone()));
            return refused(
                &state,
                &format!("Answer with one of: {}.", cases_line(step)),
                Some(step_id),
            );
        };
        set_result(
            &mut results,
            step_id,
            json!({ "state": "done", "case": chosen, "output": { "case": chosen } }),
        );
        deps.events.ended(&id, &name, step, &results[step_id]);
        if takes_missing_case(&steps, index, &chosen) {
            set_result(
                &mut results,
                step_id,
                json!({ "state": "handed", "case": chosen, "output": { "case": chosen } }),
            );
            let mut saved = state.clone();
            saved.insert("results".into(), Value::Object(results.clone()));
            saved.insert(
                "waiting".into(),
                json!({ "step": step_id, "type": "missing_case" }),
            );
            saved.insert("createdAt".into(), json!(now_ms()));
            (deps.save)(&Value::Object(saved));
            return json!({
                "protocolVersion": 1, "ok": true, "status": "needs_input", "run": id, "steps": [],
                "requiresInput": { "type": "missing_case", "step": step_id, "label": label, "prompt": handed_prompt(step, "missing_case", Some(&chosen)), "resumeToken": id },
            });
        }
    } else if waiting == "missing_case" {
        let chosen = results
            .get(step_id)
            .and_then(|result| result["case"].as_str())
            .filter(|case| !case.is_empty())
            .map(str::to_owned);
        let result = match chosen {
            Some(case) => json!({ "state": "done", "case": case, "output": { "case": case } }),
            None => json!({ "state": "done" }),
        };
        set_result(&mut results, step_id, result);
    } else {
        let output = parsed(Value::String(response.to_owned()));
        let check = check_rule(step);
        if let Some((says, Some(rule))) = &check
            && !rule_holds(Some(&output), rule)
        {
            let why = format!("its check didn't hold: {says}");
            set_result(
                &mut results,
                step_id,
                json!({ "state": "failed", "error": why, "detail": { "check": { "passed": false, "says": says } } }),
            );
            deps.events.ended(&id, &name, step, &results[step_id]);
            save_failed(&results);
            return failed(format!("\"{label}\" failed: {why}"));
        }
        let mut result = json!({ "state": "done", "output": output });
        if let Some((says, Some(_))) = &check {
            result["detail"] = json!({ "check": { "passed": true, "says": says } });
        }
        set_result(&mut results, step_id, result);
        if let Some((says, None)) = &check {
            let args = state["args"].as_object().cloned().unwrap_or_default();
            let mut saved = state.clone();
            saved.insert("results".into(), Value::Object(results.clone()));
            saved.insert(
                "waiting".into(),
                json!({ "step": step_id, "type": "check" }),
            );
            saved.insert("createdAt".into(), json!(now_ms()));
            (deps.save)(&Value::Object(saved));
            let prompt = fill_prompt(
                &format!(
                    "Check this step's result against: \"{says}\". Resume with \"pass\", or \"fail: <why>\"."
                ),
                &args,
            );
            let mut asked = json!({ "type": "check", "step": step_id, "label": label, "prompt": prompt, "resumeToken": id });
            let shown = text(&output);
            if !shown.is_empty() {
                asked["input"] = json!(clip(&redacted(&shown), HANDED_INPUT_MAX));
            }
            return json!({ "protocolVersion": 1, "ok": true, "status": "needs_input", "run": id, "steps": [], "requiresInput": asked });
        }
        deps.events.ended(&id, &name, step, &results[step_id]);
    }
    go_on(results, index + 1)
}
