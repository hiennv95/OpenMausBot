//! Turns a `session/request_permission` into the card the person answers.

use super::preview::redact_text;
use super::text::slice_utf16;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::{path::Path, sync::LazyLock};

const QUESTION_MAX: usize = 8_000;

pub(super) struct Card {
    /// The `request.opened` fields, without its id.
    pub event: Map<String, Value>,
    pub question: bool,
    /// Security: only options that grant or refuse this one call are ever selected, so nothing is saved by the engine.
    pub allow: Option<String>,
    pub reject: Option<String>,
    /// A question's option names and ids.
    pub choices: Vec<(String, String)>,
}

fn option_id(option: &Value) -> Option<String> {
    option["optionId"].as_str().map(str::to_owned)
}

fn once(options: &[Value], kind: &str) -> Option<String> {
    options
        .iter()
        .filter(|option| option["kind"] == kind)
        .find_map(option_id)
}

/// ACP's raw input is the agent's own: only a whole command string and one unambiguous absolute folder count.
fn exact_command(input: &Value, cwd: &str) -> Option<Value> {
    let input = input.as_object()?;
    let folders: Vec<&Value> = [
        "cwd",
        "Cwd",
        "workdir",
        "working_directory",
        "directory",
        "dir",
    ]
    .iter()
    .filter_map(|key| input.get(*key))
    .collect();
    let commands = commands(input);
    if folders.windows(2).any(|pair| pair[0] != pair[1])
        || commands.windows(2).any(|pair| pair[0] != pair[1])
    {
        return None;
    }
    let folder = match folders.first() {
        Some(folder) => folder.as_str()?,
        None => cwd,
    };
    let command = commands.first()?.as_str()?;
    (!command.trim().is_empty()
        && !command.contains('\0')
        && Path::new(folder).is_absolute()
        && !folder.contains('\0'))
    .then(|| json!({"command": command, "cwd": folder}))
}

fn commands(input: &Map<String, Value>) -> Vec<&Value> {
    ["command", "CommandLine"]
        .iter()
        .filter_map(|key| input.get(*key))
        .collect()
}

/// A command line or argv, quoted for POSIX sh, for the safety floor to read.
fn command_line(value: &Value) -> Option<String> {
    static BARE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[0-9A-Za-z_@%+=:,./-]+$").expect("fixed pattern"));
    if let Some(line) = value.as_str() {
        return (!line.trim().is_empty()).then(|| line.to_owned());
    }
    let words = value.as_array().filter(|words| !words.is_empty())?;
    words
        .iter()
        .map(|word| {
            let word = word.as_str()?;
            Some(if BARE.is_match(word) {
                word.to_owned()
            } else {
                format!("'{}'", word.replace('\'', "'\\''"))
            })
        })
        .collect::<Option<Vec<_>>>()
        .map(|words| words.join(" "))
}

fn reads(call: &Value) -> Vec<String> {
    let input = &call["rawInput"];
    let locations = call["locations"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|location| &location["path"]);
    let named = ["filePath", "file_path", "path"]
        .iter()
        .map(|key| &input[*key]);
    let mut paths: Vec<String> = Vec::new();
    for path in locations.chain(named).filter_map(Value::as_str) {
        if Path::new(path).is_absolute() && !paths.iter().any(|seen| seen == path) {
            paths.push(path.to_owned());
        }
    }
    paths
}

fn mcp_title(title: &str) -> bool {
    static TITLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^mcp__[0-9A-Za-z_-]+__[0-9A-Za-z_.-]+$").expect("fixed pattern")
    });
    TITLE.is_match(title)
}

/// `shown` is the call as its earlier notifications and this request describe it, for the card's words only.
pub(super) fn card(params: &Value, shown: &Value, cwd: &str) -> Card {
    let options = params["options"].as_array().cloned().unwrap_or_default();
    let call = &params["toolCall"];
    let question = call["toolCallId"]
        .as_str()
        .is_some_and(|id| id.starts_with("interaction_"));
    let shown = if question { call } else { shown };
    let kind = call["kind"].as_str().unwrap_or_default();
    let title = call["title"].as_str().unwrap_or_default();
    let tool =
        if !question && !matches!(kind, "execute" | "edit" | "delete" | "move") && mcp_title(title)
        {
            title
        } else {
            match kind {
                "execute" => "shell",
                "edit" => "edit",
                "" => "tool",
                other => other,
            }
        };
    let lower = title.to_ascii_lowercase();
    let is_shell = !question
        && kind == "execute"
        && !["mcp__", "mcp.", "mcp:"]
            .iter()
            .any(|p| lower.starts_with(p));
    let input = &shown["rawInput"];
    let raw = input["command"]
        .as_str()
        .or_else(|| shown["title"].as_str())
        .unwrap_or(tool);
    // Redacted before the cut, so a cut cannot slip part of a credential past redaction.
    let mut summary = slice_utf16(&redact_text(raw), if question { QUESTION_MAX } else { 200 });
    if !question && let Some(why) = input["justification"].as_str() {
        summary = format!("{summary}\nReason: {}", slice_utf16(&redact_text(why), 300));
    }
    let choices: Vec<(String, String)> = if question {
        options
            .iter()
            .filter_map(|option| {
                let name = option["name"].as_str()?.trim();
                (!name.is_empty()).then_some(())?;
                Some((name.to_owned(), option_id(option)?))
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut event = Map::new();
    event.insert(
        "requestType".into(),
        json!(if question { "question" } else { "permission" }),
    );
    event.insert("tool".into(), json!(redact_text(tool)));
    event.insert("summary".into(), json!(summary));
    let request = &call["rawInput"];
    if let Some(input) = request.as_object() {
        if is_shell && let Some(command) = exact_command(request, cwd) {
            event.insert("command".into(), command);
        }
        let mut lines: Vec<String> = Vec::new();
        for line in commands(input).into_iter().filter_map(command_line) {
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
        if !lines.is_empty() {
            event.insert("commandLine".into(), json!(lines.join("\n")));
        }
    }
    if kind == "read" {
        let paths = reads(call);
        if !paths.is_empty() {
            event.insert("reads".into(), json!(paths));
        }
    }
    if request["dangerouslyDisableSandbox"] == true
        || request["sandbox_permissions"] == "require_escalated"
    {
        event.insert("requiresExplicitApproval".into(), json!(true));
    }
    if !choices.is_empty() {
        let names: Vec<&str> = choices.iter().map(|(name, _)| name.as_str()).collect();
        event.insert("choices".into(), json!(names));
    }
    let allow = once(&options, "allow_once");
    let reject = once(&options, "reject_once").or_else(|| {
        options
            .iter()
            .filter(|option| {
                option["kind"]
                    .as_str()
                    .is_some_and(|kind| kind.starts_with("reject"))
            })
            .find_map(option_id)
    });
    Card {
        event,
        question,
        allow,
        reject,
        choices,
    }
}
