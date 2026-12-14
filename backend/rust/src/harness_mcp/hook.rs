use std::sync::OnceLock;

use regex::Regex;

use super::json::Json;

const BASH_MAX_TIMEOUT_TEXT: &str =
    "86400000, which is 1440 minutes, unless a lower limit is set here";
const UNKNOWN_OUTCOME: &str = "It was stopped part-way, so this is not a failure report: if it changes anything outside this shell (a merge, a push, a deploy, \
a payment, a sent message, any API write) its outcome is UNKNOWN and it may already have taken effect. Check the real state first \
(read it back from the service) and run it again only if that shows it did not happen.";

/// A hook whose handling writes conversation state, which this backend does not yet do.
#[derive(Debug, PartialEq, Eq)]
pub struct WritesState(pub &'static str);

fn object(entries: Vec<(&str, Json)>) -> Json {
    Json::Object(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

fn ignored(reason: String) -> Json {
    object(vec![
        ("ok", Json::Bool(true)),
        ("ignored", Json::String(reason)),
    ])
}

/// The answer to one Claude Code hook for a live turn, or the part of hook handling not ported yet.
pub fn ingest(body: &Json, turn_ended: bool) -> Result<Json, WritesState> {
    let name = match body.get("event") {
        Some(Json::String(name)) => name.as_str(),
        _ => "",
    };
    if turn_ended && name != "PostToolUse" {
        let name = if name.is_empty() { "unknown" } else { name };
        return Ok(ignored(format!("{name} after its turn ended")));
    }
    let empty = Json::Object(Vec::new());
    let payload = match body.get("payload") {
        Some(payload @ (Json::Object(_) | Json::Array(_))) => payload,
        _ => &empty,
    };
    match name {
        "PreCompact" => Err(WritesState("a compaction notice in the conversation")),
        "SessionStart" => match payload.get("source") {
            Some(Json::String(source)) if source == "compact" => {
                Err(WritesState("a compaction notice and the re-sent digests"))
            }
            source => Ok(ignored(format!(
                "SessionStart {}",
                source
                    .filter(|source| !matches!(source, Json::Null))
                    .map(Json::js_string)
                    .unwrap_or_default()
            ))),
        },
        "PostToolUseFailure" => Ok(shell_timeout_result(payload)),
        "PostToolUse" => {
            if !matches!(payload.get("tool_use_id"), Some(Json::String(id)) if !id.is_empty()) {
                return Ok(ignored("PostToolUse without tool_use_id".to_owned()));
            }
            if payload.get("tool_response").is_none() {
                return Ok(ignored("hook did not include a tool response".to_owned()));
            }
            Err(WritesState(
                "the tool's full result on its conversation row",
            ))
        }
        "" => Ok(ignored("unknown".to_owned())),
        other => Ok(ignored(other.to_owned())),
    }
}

fn shell_timeout_result(payload: &Json) -> Json {
    match shell_timeout_hint(
        payload.get("tool_name"),
        payload.get("tool_input"),
        payload.get("error"),
    ) {
        Some(hint) => object(vec![
            ("ok", Json::Bool(true)),
            (
                "hookSpecificOutput",
                object(vec![
                    ("hookEventName", Json::text("PostToolUseFailure")),
                    ("additionalContext", Json::String(hint)),
                ]),
            ),
        ]),
        None => ignored("tool failure without a hint".to_owned()),
    }
}

struct Patterns {
    timed_out: Regex,
    disk_scan: Regex,
    simple_disk_scan: Regex,
}

fn patterns() -> &'static Patterns {
    static PATTERNS: OnceLock<Patterns> = OnceLock::new();
    PATTERNS.get_or_init(|| Patterns {
        timed_out: Regex::new(r"(?-u:\b)Command timed out after(?-u:\b)").expect("pattern"),
        disk_scan: Regex::new(r"(?m)(?:^|[;&|(]\s*|(?-u:\b)sudo\s+)find\s+/(?:\s|$)").expect("pattern"),
        simple_disk_scan: Regex::new(
            r#"^find[ \t]+/(?:[ \t]+-(?:name|iname)[ \t]+(?:[A-Za-z0-9_.-]+|'[A-Za-z0-9_.*? -]+'|"[A-Za-z0-9_.*? -]+"))?[ \t]*$"#,
        )
        .expect("pattern"),
    })
}

/// Claude Code 2.1.296 reports a Bash call killed at its limit as a PostToolUseFailure whose error reads
/// "Command timed out after …".
fn shell_timeout_hint(
    tool_name: Option<&Json>,
    tool_input: Option<&Json>,
    error: Option<&Json>,
) -> Option<String> {
    let patterns = patterns();
    let (Some(Json::String(tool)), Some(Json::String(error))) = (tool_name, error) else {
        return None;
    };
    if tool != "Bash" || !patterns.timed_out.is_match(error) {
        return None;
    }
    let command = match tool_input.and_then(|input| input.get("command")) {
        Some(Json::String(command)) => Some(command.as_str()),
        _ => None,
    };
    let scan = command.is_some_and(|command| patterns.disk_scan.is_match(command));
    let simple_scan = command.is_some_and(|command| patterns.simple_disk_scan.is_match(command));
    let mut parts = vec![
        "That command hit the shell time limit and its output was lost. Do not rerun it the same way.".to_owned(),
    ];
    if !simple_scan {
        parts.push(UNKNOWN_OUTCOME.to_owned());
    }
    parts.push(if scan {
        "Do not search the whole disk: use `mdfind -name <name>` on macOS, or `find` in a specific folder (your workspace, home, /Applications) with -maxdepth.".to_owned()
    } else {
        format!(
            "If it needs longer, rerun it with a larger `timeout` (in milliseconds, up to {BASH_MAX_TIMEOUT_TEXT}) and keep it in the foreground until it exits. Split very long media jobs into shorter pieces."
        )
    });
    Some(parts.join(" "))
}
