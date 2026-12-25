//! `coordinate_bots`: what the tool process checks before it calls the harness (pinned Node server/drivers/agents-call.ts),
//! what the route reads from the body (server/index.ts, `/api/internal/coordinate-bots`), and the words of the answers.
use super::json::Json;
use crate::js_data::trim;
use serde_json::{Map, Value, json};

pub const MESSAGE_MAX: usize = 12_000;
const FILES_MAX: usize = 5;

const GENERAL: &str = "Provide 1-4 distinct botIds and a message of 1-12000 characters; thread is standing, new or the id of a thread you opened on that teammate, title one line of at most 80 characters, reply is resume or none, consult is a boolean, done_when at most 1000 characters, files at most 5 paths.";

/// How long zod counts a string: by code point.
fn units(text: &str) -> usize {
    text.chars().count()
}

fn blank(value: Option<&Json>) -> bool {
    matches!(value, Some(Json::String(text)) if trim(text).is_empty())
}

fn typed(value: Option<&Json>, boolean: bool) -> bool {
    match value {
        None => true,
        Some(Json::Bool(_)) => boolean,
        Some(Json::String(_)) => !boolean,
        Some(_) => false,
    }
}

fn word_id(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn nonblank_text(value: Option<&Json>) -> Option<Value> {
    match value {
        Some(Json::String(text)) if !trim(text).is_empty() => Some(json!(trim(text))),
        _ => None,
    }
}

/// The body the tool process posts to the route, or the words it answers with when the arguments cannot be used.
pub fn bridge_body(arguments: &Json) -> Result<Value, String> {
    let mut args: Vec<(String, Json)> = arguments.entries().map(<[_]>::to_vec).unwrap_or_default();
    args.retain(|(key, value)| {
        !([
            "group_id",
            "reason",
            "thread",
            "title",
            "reply",
            "done_when",
            "answers",
            "files",
        ]
        .contains(&key.as_str())
            && matches!(value, Json::String(text) if trim(text).is_empty()))
    });
    let given = Json::Object(args);
    if let Some(problem) = super::bounds::out_of_bounds("coordinate_bots", &given) {
        return Err(problem);
    }
    let get = |key: &str| given.get(key);
    let ids = get("bot_ids").or_else(|| get("botIds"));
    let done_when = get("done_when").or_else(|| get("doneWhen"));
    let group = match get("group_id") {
        None | Some(Json::Null) => {
            get("groupId").filter(|id| !matches!(id, Json::Null) && !blank(Some(id)))
        }
        Some(id) if blank(Some(id)) => {
            get("groupId").filter(|id| !matches!(id, Json::Null) && !blank(Some(id)))
        }
        other => other,
    };
    let usable = matches!(ids, Some(Json::Array(list)) if !list.is_empty() && list.iter().all(|id| matches!(id, Json::String(_))))
        && matches!(get("message"), Some(Json::String(text)) if !trim(text).is_empty())
        && match get("thread") {
            None => true,
            Some(Json::String(text)) => word_id(text),
            _ => false,
        }
        && match get("reply") {
            None => true,
            Some(Json::String(text)) => text == "resume" || text == "none",
            _ => false,
        }
        && typed(get("consult"), true)
        && typed(get("in_my_folder"), true)
        && typed(done_when, false)
        && typed(get("reason"), false)
        && typed(get("title"), false)
        && typed(get("answers"), false)
        && matches!(group, None | Some(Json::Null | Json::String(_)))
        && match get("files") {
            None | Some(Json::Null) => true,
            Some(Json::Array(list)) => {
                list.iter().all(|path| matches!(path, Json::String(_)))
                    && list
                        .iter()
                        .filter(|path| matches!(path, Json::String(text) if !trim(text).is_empty()))
                        .count()
                        <= FILES_MAX
            }
            _ => false,
        };
    if !usable {
        let keys: Vec<&str> = given
            .entries()
            .unwrap_or_default()
            .iter()
            .map(|(key, _)| key.as_str())
            .collect();
        return Err(format!(
            "coordinate_bots takes snake_case arguments: bot_ids (an array of 1-4 teammate ids) and message are required; group_id, reason, rework, title, thread (\"standing\", \"new\" or the id of a thread you opened on that teammate), reply (\"resume\" or \"none\"), consult (true or false), in_my_folder (true or false), done_when, answers and files (an array of at most 5 file paths) are optional. Received: {}.",
            if keys.is_empty() {
                "none".to_owned()
            } else {
                keys.join(", ")
            }
        ));
    }
    let value = |key: &str| get(key).and_then(|value| serde_json::to_value(value).ok());
    let mut body = Map::new();
    let mut put = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            body.insert(key.to_owned(), value);
        }
    };
    put(
        "groupId",
        match group {
            Some(Json::String(text)) if !trim(text).is_empty() => Some(json!(trim(text))),
            _ => None,
        },
    );
    put("botIds", ids.and_then(|ids| serde_json::to_value(ids).ok()));
    put("message", value("message"));
    put("reason", nonblank_text(get("reason")));
    put("rework", value("rework"));
    put("thread", value("thread"));
    put("reply", value("reply"));
    put("title", nonblank_text(get("title")));
    put("consult", value("consult"));
    put("inMyFolder", value("in_my_folder"));
    put("done_when", nonblank_text(done_when));
    put("answers", nonblank_text(get("answers")));
    if let Some(Json::Array(list)) = get("files") {
        let kept: Vec<Value> = list
            .iter()
            .filter_map(|path| match path {
                Json::String(text) if !trim(text).is_empty() => Some(json!(text)),
                _ => None,
            })
            .collect();
        if !kept.is_empty() {
            put("files", Some(Value::Array(kept)));
        }
    }
    Ok(Value::Object(body))
}

/// What a call asks for, as the route reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub group_id: Option<String>,
    pub bot_ids: Vec<String>,
    pub message: String,
    pub reason: Option<String>,
    pub rework: bool,
    pub thread: String,
    pub title: Option<String>,
    pub resume: bool,
    pub consult: bool,
    pub in_my_folder: Option<bool>,
    pub done_when: Option<String>,
    pub answers: Option<String>,
    pub files: Vec<String>,
    /// The stored copies of `files`, once they are staged: each as the ledger keeps it.
    pub passed: Vec<Value>,
    /// The recipient's folder that a new thread is filed in (`start_thread`).
    pub project: Option<String>,
    /// A new thread that goes to the archive when its work ends.
    pub one_shot: bool,
}

enum Fault {
    TooBig(&'static str),
    Other,
}

fn text_field(
    body: &Value,
    key: &'static str,
    min: usize,
    max: usize,
    trimmed: bool,
    faults: &mut Vec<Fault>,
) -> Option<String> {
    let text = match body.get(key) {
        None => return None,
        Some(Value::String(text)) => text,
        Some(_) => {
            faults.push(Fault::Other);
            return None;
        }
    };
    let text = if trimmed { trim(text) } else { text };
    if units(text) > max {
        faults.push(Fault::TooBig(key));
        return None;
    }
    if units(text) < min {
        faults.push(Fault::Other);
        return None;
    }
    Some(text.to_owned())
}

fn one_line(text: &str) -> bool {
    text.encode_utf16().all(|unit| {
        !(unit < 0x20 || (0x7f..=0x9f).contains(&unit) || unit == 0x2028 || unit == 0x2029)
    })
}

fn flag(body: &Value, key: &str, default: Option<bool>, faults: &mut Vec<Fault>) -> Option<bool> {
    match body.get(key) {
        None => default,
        Some(Value::Bool(flag)) => Some(*flag),
        Some(_) => {
            faults.push(Fault::Other);
            default
        }
    }
}

/// The route's reading of the body, or the 400 sentence.
pub fn route_call(body: &Value) -> Result<Call, String> {
    let mut faults = Vec::new();
    if !body.is_object() {
        return Err(GENERAL.to_owned());
    }
    let group_id = match body.get("groupId") {
        None => None,
        Some(Value::String(text)) if (1..=128).contains(&units(text)) => Some(text.clone()),
        Some(_) => {
            faults.push(Fault::Other);
            None
        }
    };
    let mut bot_ids = Vec::new();
    match body.get("botIds") {
        Some(Value::Array(list)) => {
            for id in list {
                match id {
                    Value::String(text) if (1..=128).contains(&units(text)) => {
                        bot_ids.push(text.clone())
                    }
                    _ => faults.push(Fault::Other),
                }
            }
            let repeated = bot_ids.len() == list.len()
                && bot_ids
                    .iter()
                    .collect::<std::collections::HashSet<_>>()
                    .len()
                    != bot_ids.len();
            if !(1..=4).contains(&list.len()) || repeated {
                faults.push(Fault::Other);
            }
        }
        _ => faults.push(Fault::Other),
    }
    let message = text_field(body, "message", 1, MESSAGE_MAX, true, &mut faults);
    if body.get("message").is_none() {
        faults.push(Fault::Other);
    }
    let reason = text_field(body, "reason", 0, 200, true, &mut faults);
    let rework = flag(body, "rework", Some(false), &mut faults);
    let thread = if body.get("thread").is_none() {
        Some("standing".to_owned())
    } else {
        text_field(body, "thread", 1, 128, true, &mut faults)
    };
    let title = text_field(body, "title", 0, 80, true, &mut faults);
    if title.as_deref().is_some_and(|title| !one_line(title)) {
        faults.push(Fault::Other);
    }
    let resume = match body.get("reply") {
        None => true,
        Some(Value::String(text)) if text == "resume" => true,
        Some(Value::String(text)) if text == "none" => false,
        Some(_) => {
            faults.push(Fault::Other);
            true
        }
    };
    let consult = flag(body, "consult", Some(false), &mut faults);
    let in_my_folder = flag(body, "inMyFolder", None, &mut faults);
    let done_when = text_field(body, "done_when", 0, 1000, true, &mut faults);
    let answers = text_field(body, "answers", 1, 128, true, &mut faults);
    let mut files = Vec::new();
    match body.get("files") {
        None => {}
        Some(Value::Array(list)) => {
            for path in list {
                match path {
                    Value::String(text) if (1..=2000).contains(&units(trim(text))) => {
                        files.push(trim(text).to_owned())
                    }
                    _ => faults.push(Fault::Other),
                }
            }
            if list.len() > FILES_MAX {
                faults.push(Fault::Other);
            }
        }
        Some(_) => faults.push(Fault::Other),
    }
    if !faults.is_empty() {
        return Err(too_long(&faults).unwrap_or_else(|| GENERAL.to_owned()));
    }
    let thread = thread.unwrap_or_default();
    Ok(Call {
        one_shot: thread == "new",
        project: None,
        group_id,
        bot_ids,
        message: message.unwrap_or_default(),
        reason,
        rework: rework.unwrap_or(false),
        thread,
        title,
        resume,
        consult: consult.unwrap_or(false),
        in_my_folder,
        done_when,
        answers,
        files,
        passed: Vec::new(),
    })
}

fn too_long(faults: &[Fault]) -> Option<String> {
    let mut said = Vec::new();
    for fault in faults {
        let Fault::TooBig(field) = fault else {
            return None;
        };
        let (max, how) = match *field {
            "message" => (
                MESSAGE_MAX,
                "Send only what the teammate needs to start, and save the long detail to a file in this folder and name its path, then call coordinate_bots again.",
            ),
            "done_when" => (
                1000,
                "Say in a sentence or two what finished looks like, then call coordinate_bots again.",
            ),
            "title" => (80, "Use a shorter title, then call coordinate_bots again."),
            "reason" => (
                200,
                "Say why in one short line, then call coordinate_bots again.",
            ),
            _ => return None,
        };
        said.push(format!(
            "{field} is over its {max}-character limit, so nothing was done. {how}"
        ));
    }
    (!said.is_empty()).then(|| said.join(" "))
}

/// The harness's answer as the tool result the model reads (`apiAnswer`).
pub fn api_answer(accepted: bool, status: u16, body: &Value) -> (String, bool) {
    if !accepted {
        let error = match body.get("error") {
            None | Some(Value::Null) => format!("HTTP {status}"),
            Some(Value::String(text)) => text.clone(),
            Some(other) => other.to_string(),
        };
        return (
            error,
            body.get("instructionOnly") != Some(&Value::Bool(true)),
        );
    }
    let failed = body.get("error").is_some_and(|error| {
        !matches!(error, Value::Null | Value::Bool(false)) && error != "" && error != 0
    });
    (body.to_string(), failed)
}

/// What a call tells the bot to do next (`coordinateResultMessage`).
pub fn result_message(reply: &str, answered_only: bool, outcomes: &[&str]) -> String {
    let has = |outcome: &str| outcomes.contains(&outcome);
    if reply == "none" {
        if has("indeterminate") {
            return format!(
                "Check the receipts for unconfirmed additions. Do not resend them.{} Nothing comes back and nothing resumes you. Continue your turn.",
                if has("queued") {
                    " Some work is queued."
                } else {
                    ""
                }
            );
        }
        if !has("queued") {
            return "Sent one way. Nothing comes back and nothing resumes you; continue your turn."
                .to_owned();
        }
        return if has("injected") {
            "Sent one way, and some work is queued. Nothing comes back and nothing resumes you; continue your turn."
        } else {
            "Queued one way. Nothing comes back and nothing resumes you; continue your turn."
        }
        .to_owned();
    }
    if answered_only {
        return "Answered for the person. Nothing from this call comes back or resumes you; continue your turn and tell the person what you answered.".to_owned();
    }
    if reply == "poll" {
        "Handed to the coordinator. Read each result with assignment_status (id: a receipt's requestId, or rootId for the whole call), long-polling with wait_ms.".to_owned()
    } else {
        "End your turn after sending all work. These actual teammates will reply and resume you automatically. Do not poll or wait.".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fuzz target's checks on a fixed stream of mutated inputs, for machines without a fuzzer. The route refuses some
    /// of what the tool sends (a repeated id, a body over a limit), as in pinned Node.
    #[test]
    fn what_the_tool_sends_is_what_the_route_reads_for_mutated_inputs() {
        let seeds = [
            r#"{"bot_ids":["a","b"],"message":"m","thread":"new","reply":"none","files":["x"],"done_when":" d "}"#,
            r#"{"botIds":["a"],"message":"  m  ","title":"t","consult":true,"group_id":" g "}"#,
        ];
        let mut state = 0x2026_1224_u64;
        let mut next = move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as usize
        };
        let (mut sent, mut read) = (0, 0);
        for _ in 0..20_000 {
            let mut bytes = seeds[next() % seeds.len()].as_bytes().to_vec();
            for _ in 0..next() % 4 {
                let at = next() % bytes.len();
                match next() % 3 {
                    0 => bytes[at] = b" \"[]{},:0a\\".get(next() % 12).copied().unwrap_or(b'a'),
                    1 => drop(bytes.remove(at)),
                    _ => bytes.insert(at, b'"'),
                }
            }
            if let Ok(arguments) = serde_json::from_slice::<Json>(&bytes)
                && let Ok(body) = bridge_body(&arguments)
            {
                sent += 1;
                if let Ok(call) = route_call(&body) {
                    assert!((1..=4).contains(&call.bot_ids.len()) && call.files.len() <= FILES_MAX);
                    assert!(!call.message.is_empty());
                }
            }
            if let Ok(body) = serde_json::from_slice::<Value>(&bytes)
                && let Ok(call) = route_call(&body)
            {
                let distinct: std::collections::HashSet<_> = call.bot_ids.iter().collect();
                assert_eq!(distinct.len(), call.bot_ids.len());
                read += 1;
            }
        }
        assert!(sent > 1000 && read > 1000, "{sent} {read}");
    }
}
