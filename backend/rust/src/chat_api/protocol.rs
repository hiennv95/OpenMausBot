//! What a provider answers, read as Node's `openai-chat-protocol.ts` and `openai-chat-refusals.ts` read it.
use super::text::slice_utf16;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, sync::LazyLock};

const MAX_REPLY_TOOL_CALLS: i64 = 32;
const MAX_ARGUMENT_CHARS: usize = 256_000;
const MAX_TOOL_CALL_ID_CHARS: usize = 8_192;
const MAX_REASONING_DETAIL_CHARS: usize = 4_000_000;

macro_rules! re {
    ($pattern:expr) => {{
        static PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).expect("pattern"));
        &*PATTERN
    }};
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Refusal {
    ToolsNeedResponses,
    ResponsesUnavailable,
    SummariesRefused,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Kind {
    /// Node's `ChatProtocolError`: the provider's answer was not usable.
    Protocol,
    /// The stream closed with neither a finish reason nor `[DONE]`.
    Truncated,
    RejectedToolCall(Value),
    Http,
    TooLarge,
    ToolsUnsupported,
    ReasoningReplay,
    Route(Refusal),
    /// No answer arrived, or the body broke off.
    Transport,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Fault {
    pub kind: Kind,
    pub status: Option<u16>,
    pub message: String,
}

impl Fault {
    pub fn new(kind: Kind, message: impl Into<String>) -> Self {
        Self {
            kind,
            status: None,
            message: message.into(),
        }
    }

    pub fn protocol(message: impl Into<String>) -> Self {
        Self::new(Kind::Protocol, message)
    }

    /// `instanceof ChatProtocolError`.
    pub fn is_protocol(&self) -> bool {
        matches!(
            self.kind,
            Kind::Protocol | Kind::Truncated | Kind::RejectedToolCall(_)
        )
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(super) struct Usage {
    pub input: f64,
    pub output: f64,
    pub cached_input: Option<f64>,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub(super) struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
    /// Gemini's thought signature, sent back with the call.
    pub extra_content: Option<Value>,
}

impl ToolCall {
    pub fn value(&self) -> Value {
        let mut call = json!({"id": self.id, "type": "function",
            "function": {"name": self.name, "arguments": self.arguments}});
        if let Some(extra) = &self.extra_content {
            call["extra_content"] = extra.clone();
        }
        call
    }
}

#[derive(Debug, Default)]
pub(super) struct Completion {
    pub text: String,
    pub reasoning: String,
    pub usage: Option<Usage>,
    pub tool_calls: Vec<ToolCall>,
    pub finish: Option<String>,
    pub protocol_reasoning: String,
    pub details: Vec<Value>,
    /// Every output item of a Responses reply, for the next round of this turn only.
    pub output: Vec<Value>,
}

/// OpenRouter streams text and summary fragments; other entries stay opaque, ordered blocks.
#[derive(Default)]
pub(super) struct Details {
    pub blocks: Vec<Value>,
    chars: usize,
}

impl Details {
    pub fn add(&mut self, value: &Value, streaming: bool) -> Result<(), Fault> {
        if value.is_null() {
            return Ok(());
        }
        let Some(blocks) = value
            .as_array()
            .filter(|blocks| blocks.iter().all(Value::is_object))
        else {
            return Err(Fault::protocol(
                "provider returned invalid reasoning details",
            ));
        };
        self.chars += value.to_string().len();
        if self.chars > MAX_REASONING_DETAIL_CHARS {
            return Err(Fault::protocol(
                "provider reasoning details exceeded the size limit",
            ));
        }
        for block in blocks {
            let field = match block["type"].as_str() {
                Some("reasoning.text") => Some("text"),
                Some("reasoning.summary") => Some("summary"),
                _ => None,
            };
            let merges = streaming
                && self.blocks.last().is_some_and(|previous| {
                    field.is_some_and(|field| {
                        previous["type"] == block["type"]
                            && matches!(previous["signature"].as_str(), None | Some(""))
                            && [&previous[field], &block[field]]
                                .iter()
                                .all(|part| part.is_null() || part.is_string())
                            && ["index", "id", "format"].iter().all(|key| {
                                previous[*key].is_null()
                                    || block[*key].is_null()
                                    || previous[*key] == block[*key]
                            })
                    })
                });
            match (merges, field, self.blocks.last_mut()) {
                (true, Some(field), Some(previous)) => {
                    let joined = format!(
                        "{}{}",
                        previous[field].as_str().unwrap_or_default(),
                        block[field].as_str().unwrap_or_default()
                    );
                    let mut merged = previous.as_object().cloned().unwrap_or_default();
                    for (key, value) in block.as_object().into_iter().flatten() {
                        let kept = ["index", "id", "format", "signature"].contains(&key.as_str());
                        if !(kept && value.is_null() && !previous[key.as_str()].is_null()) {
                            merged.insert(key.clone(), value.clone());
                        }
                    }
                    merged.insert(field.into(), json!(joined));
                    *previous = Value::Object(merged);
                }
                _ => self.blocks.push(block.clone()),
            }
        }
        Ok(())
    }
}

/// One accumulator per completion: indexes identify deltas, ids correlate results.
#[derive(Default)]
pub(super) struct ToolCalls {
    calls: BTreeMap<i64, ToolCall>,
    argument_chars: i64,
    /// The pre-tools `function_call` field: one call, no id.
    legacy_name: String,
    legacy_arguments: String,
    legacy_error: Option<&'static str>,
}

impl ToolCalls {
    pub fn add_legacy(&mut self, value: &Value) {
        if value.is_null() || self.legacy_error.is_some() {
            return;
        }
        let Some(function) = value.as_object() else {
            self.legacy_error = Some("provider returned an invalid function_call");
            return;
        };
        for (field, into) in [
            ("name", &mut self.legacy_name),
            ("arguments", &mut self.legacy_arguments),
        ] {
            match function.get(field) {
                None | Some(Value::Null) => {}
                Some(Value::String(part)) => into.push_str(part),
                Some(_) => {
                    self.legacy_error =
                        Some("provider returned invalid function_call arguments or name");
                    return;
                }
            }
        }
        if self.legacy_name.len() > 64 || self.legacy_arguments.len() > MAX_ARGUMENT_CHARS {
            self.legacy_error = Some("provider tool calls exceeded the size limit");
            self.legacy_name.clear();
            self.legacy_arguments.clear();
        }
    }

    pub fn add(&mut self, value: &Value, streaming: bool) -> Result<(), Fault> {
        if value.is_null() {
            return Ok(());
        }
        let Some(deltas) = value.as_array() else {
            return Err(Fault::protocol("provider returned invalid tool_calls"));
        };
        // Streamed chunks may repeat a field as null or "" after the first.
        let omitted = |field: Option<&Value>| match field {
            None => true,
            Some(Value::Null) => streaming,
            Some(Value::String(text)) => streaming && text.is_empty(),
            Some(_) => false,
        };
        for (position, delta) in deltas.iter().enumerate() {
            let index = if !streaming {
                Some(position as i64)
            } else if delta["index"].is_null() {
                self.slot_of(&delta["id"])
            } else {
                delta["index"]
                    .as_f64()
                    .filter(|index| index.fract() == 0.0)
                    .map(|index| index as i64)
            };
            let (Some(delta), Some(index)) = (
                delta.as_object(),
                index.filter(|index| (0..MAX_REPLY_TOOL_CALLS).contains(index)),
            ) else {
                return Err(Fault::protocol(
                    "provider returned an invalid tool-call index",
                ));
            };
            let mut call = self.calls.get(&index).cloned().unwrap_or_default();
            if !omitted(delta.get("type")) && delta["type"] != "function" {
                return Err(Fault::protocol("unsupported tool-call type"));
            }
            if !omitted(delta.get("id")) {
                let id = delta["id"].as_str().filter(|id| {
                    !id.is_empty()
                        && id.len() <= MAX_TOOL_CALL_ID_CHARS
                        && (call.id.is_empty() || call.id == *id)
                });
                call.id = id
                    .ok_or_else(|| Fault::protocol("provider changed or omitted a tool-call ID"))?
                    .to_owned();
            }
            if let Some(function) = delta.get("function") {
                let Some(function) = function.as_object() else {
                    return Err(Fault::protocol(
                        "provider returned an invalid tool-call function",
                    ));
                };
                for field in ["name", "arguments"] {
                    if omitted(function.get(field)) {
                        continue;
                    }
                    let part = function[field].as_str().ok_or_else(|| {
                        Fault::protocol("provider returned invalid tool-call arguments or name")
                    })?;
                    if field == "name" {
                        call.name.push_str(part);
                    } else {
                        call.arguments.push_str(part);
                        self.argument_chars += part.len() as i64;
                    }
                }
            }
            if let Some(extra) = delta.get("extra_content").filter(|extra| extra.is_object()) {
                let previous = call
                    .extra_content
                    .as_ref()
                    .map_or(0, |extra| extra.to_string().len());
                self.argument_chars += extra.to_string().len() as i64 - previous as i64;
                call.extra_content = Some(extra.clone());
            }
            if call.name.len() > 64 || self.argument_chars > MAX_ARGUMENT_CHARS as i64 {
                return Err(Fault::protocol(
                    "provider tool calls exceeded the size limit",
                ));
            }
            self.calls.insert(index, call);
        }
        Ok(())
    }

    /// Gemini streams each call whole, with an id and no index.
    fn slot_of(&self, id: &Value) -> Option<i64> {
        let id = id.as_str().filter(|id| !id.is_empty())?;
        if let Some((slot, _)) = self.calls.iter().find(|(_, call)| call.id == id) {
            return Some(*slot);
        }
        Some(self.calls.keys().next_back().map_or(0, |last| last + 1))
    }

    pub fn len(&self) -> usize {
        self.calls.len()
    }

    pub fn finish(self, reason: Option<&str>, malformed: bool) -> Result<Vec<ToolCall>, Fault> {
        let mut calls: Vec<ToolCall> = self.calls.into_values().collect();
        if malformed {
            return Err(Fault::protocol(
                "provider stream contained a malformed completion frame",
            ));
        }
        let incomplete =
            || Fault::protocol("provider ended for tool calls without a complete call");
        // A legacy call counts only alone.
        if calls.is_empty() {
            if let Some(error) = self.legacy_error {
                return Err(Fault::protocol(error));
            }
            if !self.legacy_name.is_empty() {
                calls.push(ToolCall {
                    id: format!("call_{}", uuid::Uuid::new_v4().simple()),
                    name: self.legacy_name,
                    arguments: self.legacy_arguments,
                    extra_content: None,
                });
            } else if !self.legacy_arguments.is_empty() {
                return Err(incomplete());
            }
        }
        let asked = matches!(reason, Some("tool_calls" | "function_call"));
        if calls.is_empty() {
            return if asked { Err(incomplete()) } else { Ok(calls) };
        }
        if !matches!(reason, None | Some("tool_calls" | "function_call" | "stop")) {
            return Err(Fault::protocol(
                "provider tool calls were truncated or malformed",
            ));
        }
        let name = re!(r"^[A-Za-z0-9_-]{1,64}$");
        let mut ids = std::collections::HashSet::new();
        for call in &calls {
            if call.id.is_empty() || !ids.insert(call.id.as_str()) || !name.is_match(&call.name) {
                return Err(Fault::protocol(
                    "provider returned an incomplete or duplicate tool call",
                ));
            }
        }
        Ok(calls)
    }
}

/// A call's arguments as its tool gets them; an empty string is no arguments.
pub(super) fn tool_arguments(
    text: &str,
    redact: &dyn Fn(&str) -> String,
) -> Result<Map<String, Value>, Fault> {
    let shown = || {
        let safe: Vec<char> = redact(text).chars().collect();
        if safe.len() <= 1_000 {
            safe.iter().collect::<String>()
        } else {
            format!(
                "{} … {}",
                safe[..500].iter().collect::<String>(),
                safe[safe.len() - 500..].iter().collect::<String>()
            )
        }
    };
    let trimmed = text.trim();
    let length = text.encode_utf16().count();
    let parsed =
        crate::json_input::from_str::<Value>(if trimmed.is_empty() { "{}" } else { trimmed })
            .map_err(|_| {
                Fault::protocol(format!(
                    "tool arguments are not complete JSON; you sent {length} characters: {}",
                    shown()
                ))
            })?;
    match parsed {
        Value::Object(args) => Ok(args),
        _ => Err(Fault::protocol(format!(
            "tool arguments must be a JSON object; you sent {length} characters: {}",
            shown()
        ))),
    }
}

/// The calls as the next request replays them: arguments that do not parse go back as `{}`.
pub(super) fn replayable(calls: &[ToolCall]) -> Vec<Value> {
    calls
        .iter()
        .map(|call| {
            let trimmed = call.arguments.trim();
            let mut call = call.clone();
            call.arguments =
                if !trimmed.is_empty() && tool_arguments(trimmed, &|_| String::new()).is_ok() {
                    trimmed.to_owned()
                } else {
                    "{}".to_owned()
                };
            call.value()
        })
        .collect()
}

fn parsed(body: &str) -> Value {
    crate::json_input::from_str::<Value>(body).unwrap_or(Value::Null)
}

/// A body's own error: `error`, or MiniMax's `base_resp` under HTTP 200.
fn provider_error(json: &Value) -> Option<String> {
    match &json["error"] {
        Value::String(error) => return Some(error.clone()),
        Value::Object(error) => {
            return Some(
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
                    .to_owned(),
            );
        }
        _ => {}
    }
    let code = json["base_resp"]["status_code"].as_f64()?;
    if code == 0.0 {
        return None;
    }
    let message = json["base_resp"]["status_msg"].as_str().unwrap_or_default();
    Some(if message.is_empty() {
        format!("upstream error {code}")
    } else {
        format!("upstream error {code}: {message}")
    })
}

/// `httpErrorDetail`.
pub(super) fn error_detail(body: &str) -> String {
    let json = parsed(body);
    let Some(message) = provider_error(&json).filter(|message| message != "unknown error") else {
        return slice_utf16(body, 500);
    };
    let code = json["error"]["code"]
        .as_str()
        .filter(|code| re!(r"^[a-z][a-z0-9_]*$").is_match(code));
    let mut detail = slice_utf16(&message, 500);
    if let Some(code) = code {
        detail.push_str(&format!(" ({code})"));
    }
    detail
}

fn refused_call(error: &Value) -> bool {
    matches!(
        error["code"].as_str(),
        Some("tool_use_failed" | "invalid_tool_call" | "incomplete_tool_call")
    )
}

/// `completionError`.
pub(super) fn completion_error(json: &Value, label: &str) -> Option<Fault> {
    let message = provider_error(json).filter(|message| !message.is_empty())?;
    let text = format!(
        "provider returned a {label}: {}",
        slice_utf16(&message, 200)
    );
    if refused_call(&json["error"]) {
        return Some(Fault::new(
            Kind::RejectedToolCall(json["error"].clone()),
            text,
        ));
    }
    let code = &json["error"]["code"];
    let status = if code == "rate_limit_exceeded" {
        Some(429)
    } else {
        code.as_u64().and_then(|code| u16::try_from(code).ok())
    };
    Some(Fault {
        kind: Kind::Protocol,
        status,
        message: text,
    })
}

fn rejects_tools(status: u16, body: &str) -> bool {
    if status != 400 && status != 422 {
        return false;
    }
    let json = parsed(body);
    let error = &json["error"];
    if error["param"] == "tools" && error["code"] == "unsupported_parameter" {
        return true;
    }
    let message = match &error["message"] {
        Value::Null => error.as_str(),
        message => message.as_str(),
    };
    message.is_some_and(|message| {
        re!(r"(?i)\bdoes not support (?:tools|tool calling|function calling)(?:[.!]?$|[.!]?\s)")
            .is_match(message)
            || re!(r"(?i)\b(?:tools|tool calling|function calling) (?:is|are) not supported\b")
                .is_match(message)
            || re!(r#"(?i)^(?:unsupported|unknown|unrecognized) (?:parameter|field):?\s*['"]?tools['"]?[.!]?$"#)
                .is_match(message.trim())
    })
}

fn rejects_reasoning_replay(status: u16, body: &str) -> bool {
    if status != 400 && status != 422 {
        return false;
    }
    let json = parsed(body);
    let message = match &json["error"]["message"] {
        Value::Null => json["error"].as_str(),
        message => message.as_str(),
    };
    message.is_some_and(|message| {
        re!(r"\breasoning_content\b").is_match(message)
            && re!(r"(?i)\b(?:unsupported|not supported|unknown|unrecognized|unexpected|not permitted|not allowed)\b")
                .is_match(message)
    })
}

fn too_large(status: u16, body: &str) -> bool {
    if status == 413 || re!(r"(?i)\b(?:request entity|payload|request) too large\b").is_match(body)
    {
        return true;
    }
    if status != 400 {
        return false;
    }
    let json = parsed(body);
    let error = &json["error"];
    let context = |value: &Value| {
        matches!(
            value.as_str(),
            Some("context_length_exceeded" | "exceed_context_size_error")
        )
    };
    context(&error["code"])
        || context(&error["type"])
        || (error["type"] == "invalid_request_error"
            && re!(r"(?i)request exceeds the context window")
                .is_match(error["message"].as_str().unwrap_or_default()))
}

/// `routeRefusal`: what the provider said that moves a model to another route.
pub(super) fn route_refusal(
    responses: bool,
    off: bool,
    status: u16,
    body: &str,
) -> Option<Refusal> {
    if !responses {
        if status != 400 && status != 422 {
            return None;
        }
        let needs = re!(r"(?i)\bv1/responses\b").is_match(body)
            && re!(r"(?i)\breasoning_effort\b").is_match(body);
        let again = off && re!(r"(?i)\breasoning[._]effort\b|'none'").is_match(body);
        return (needs || again).then_some(Refusal::ToolsNeedResponses);
    }
    let json = parsed(body);
    let error = &json["error"];
    let message = error["message"].as_str().unwrap_or_default();
    if status == 400
        && (error["param"] == "reasoning.summary"
            || re!(r"(?i)\breasoning summar").is_match(message))
    {
        return Some(Refusal::SummariesRefused);
    }
    if status == 404 || status == 405 {
        return (error["code"] != "model_not_found").then_some(Refusal::ResponsesUnavailable);
    }
    ((status == 401 || status == 403) && re!(r"(?i)\bmissing scopes?\b").is_match(message))
        .then_some(Refusal::ResponsesUnavailable)
}

/// The failure of a refused request, after the provider's own wording and the route refusals.
pub(super) fn http_fault(label: &str, status: u16, body: &str, replayed_reasoning: bool) -> Fault {
    let detail = if body.is_empty() {
        String::new()
    } else {
        format!(": {}", error_detail(body))
    };
    let message = format!("{label} HTTP {status}{detail}");
    let refused = parsed(body);
    let kind = if too_large(status, body) {
        Kind::TooLarge
    } else if rejects_tools(status, body) {
        Kind::ToolsUnsupported
    } else if status == 400 && refused_call(&refused["error"]) {
        Kind::RejectedToolCall(refused["error"].clone())
    } else if replayed_reasoning && rejects_reasoning_replay(status, body) {
        Kind::ReasoningReplay
    } else {
        Kind::Http
    };
    Fault {
        kind,
        status: Some(status),
        message,
    }
}

/// What the person reads once a refused tool call is not retried.
pub(super) fn refused_call_failure(fault: &Fault, earlier_steps: bool) -> String {
    let words = match &fault.kind {
        Kind::RejectedToolCall(refusal) => refusal["message"].as_str().unwrap_or(&fault.message),
        _ => &fault.message,
    };
    let what = re!(r"attempted to call tool '([^']+)'")
        .captures(words)
        .map_or_else(
            || "made a tool call the provider rejected".to_owned(),
            |found| format!("tried to use a tool it was not given (\"{}\")", &found[1]),
        );
    let next = if earlier_steps {
        "The steps before it already ran, so ask only for what's left."
    } else {
        "Nothing ran. Retry; if it keeps happening, rephrase the request or choose another model."
    };
    format!(
        "The model {what}. {next} Provider: {}",
        slice_utf16(words, 200)
    )
}
