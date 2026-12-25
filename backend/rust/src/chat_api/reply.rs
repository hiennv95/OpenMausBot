//! Reads one reply, streamed or whole, and builds the Responses API request. Pinned Node: `completeOn` in
//! `openai-chat.ts`, and `openai-responses.ts`.
use super::protocol::{Completion, Details, Fault, Kind, ToolCalls, Usage, completion_error};
use super::sse::{Frames, frame_data};
use super::text::slice_utf16;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};

/// Called with each shown piece; `true` for reasoning.
pub(super) type Deltas<'a> = dyn FnMut(&str, bool) + Send + 'a;
/// The fault an HTTP status in the middle of a stream stands for.
pub(super) type Failure<'a> = dyn Fn(u16, &str) -> Fault + Send + Sync + 'a;

const MAX_FRAME: usize = 2_000_000;
/// `response.created` and `response.completed` echo the request's instructions and tools.
const MAX_RESPONSES_FRAME: usize = 16_000_000;

#[derive(Clone, Copy)]
pub(super) struct Reading {
    /// Whether this engine shows reasoning.
    pub reasoning: bool,
    /// Mistral answers with a list of typed chunks.
    pub chunked_content: bool,
}

impl Reading {
    fn content(self, content: &Value) -> String {
        match content {
            Value::String(text) => text.clone(),
            Value::Array(chunks) if self.chunked_content => chunks
                .iter()
                .filter(|chunk| chunk["type"] == "text")
                .filter_map(|chunk| chunk["text"].as_str())
                .collect(),
            _ => String::new(),
        }
    }
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|number| *number >= 0.0)
}

fn completion_usage(json: &Value) -> Option<Usage> {
    let usage = match &json["usage"] {
        Value::Null => &json["x_groq"]["usage"],
        usage => usage,
    };
    usage.is_object().then(|| Usage {
        input: usage["prompt_tokens"].as_f64().unwrap_or(0.0),
        output: usage["completion_tokens"].as_f64().unwrap_or(0.0),
        cached_input: number(&usage["prompt_tokens_details"]["cached_tokens"]),
    })
}

/// A whole JSON answer.
pub(super) fn whole(body: &str, reading: Reading) -> Result<Completion, Fault> {
    let json = crate::json_input::from_str::<Value>(body)
        .map_err(|_| Fault::protocol("provider returned no completion message"))?;
    if let Some(fault) = completion_error(&json, "completion error") {
        return Err(fault);
    }
    let choice = &json["choices"][0];
    let message = &choice["message"];
    let keys = [
        "content",
        "reasoning_content",
        "reasoning",
        "reasoning_details",
        "tool_calls",
        "function_call",
    ];
    if !message
        .as_object()
        .is_some_and(|message| keys.iter().any(|key| message.contains_key(*key)))
    {
        return Err(Fault::protocol("provider returned no completion message"));
    }
    let mut calls = ToolCalls::default();
    calls.add(&message["tool_calls"], false)?;
    calls.add_legacy(&message["function_call"]);
    let mut details = Details::default();
    details.add(&message["reasoning_details"], false)?;
    let reasoning = match &message["reasoning_content"] {
        Value::Null => message["reasoning"].as_str(),
        reasoning => reasoning.as_str(),
    }
    .unwrap_or_default();
    let finish = choice["finish_reason"].as_str().map(str::to_owned);
    Ok(Completion {
        text: reading.content(&message["content"]),
        reasoning: if reading.reasoning {
            reasoning.to_owned()
        } else {
            String::new()
        },
        usage: completion_usage(&json),
        tool_calls: calls.finish(finish.as_deref(), false)?,
        finish,
        protocol_reasoning: reasoning.to_owned(),
        details: details.blocks,
        output: Vec::new(),
    })
}

/// A streamed Chat Completions reply.
pub(super) struct ChatStream {
    reading: Reading,
    frames: Frames,
    completion: Completion,
    calls: ToolCalls,
    details: Details,
    malformed: bool,
    saw_choice: bool,
}

impl ChatStream {
    pub fn new(reading: Reading) -> Self {
        Self {
            reading,
            frames: Frames::new(MAX_FRAME),
            completion: Completion::default(),
            calls: ToolCalls::default(),
            details: Details::default(),
            malformed: false,
            saw_choice: false,
        }
    }

    /// `true` once `[DONE]` arrived.
    pub fn push(
        &mut self,
        bytes: &[u8],
        deltas: &mut Deltas,
        fail: &Failure,
    ) -> Result<bool, Fault> {
        let text = self.frames.decode(bytes);
        for frame in self.frames.push(&text)? {
            if self.consume(&frame, false, deltas, fail)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The body ended without `[DONE]`.
    pub fn end(&mut self, deltas: &mut Deltas, fail: &Failure) -> Result<(), Fault> {
        let mut finished = false;
        let rest = self.frames.tail().trim().to_owned();
        let held = self.frames.end()?;
        for (index, frame) in held.iter().enumerate() {
            if finished {
                break;
            }
            finished = self.consume(frame.trim(), index == held.len() - 1, deltas, fail)?;
        }
        // MiniMax closes after the finish_reason chunk and never sends `[DONE]`.
        if finished || self.completion.finish.is_some() {
            return Ok(());
        }
        if !self.saw_choice
            && let Ok(body) = crate::json_input::from_str::<Value>(&rest)
            && let Some(fault) = completion_error(&body, "completion error")
        {
            return Err(fault);
        }
        Err(Fault::new(
            Kind::Truncated,
            "Stream ended before completion",
        ))
    }

    pub fn finish(mut self, local: bool) -> Result<Completion, Fault> {
        if !self.saw_choice {
            return Err(Fault::protocol(
                "provider returned no streaming completion choice",
            ));
        }
        // A local model's cut reply may hold half a call.
        if !(local && self.completion.finish.as_deref() == Some("length")) {
            self.completion.tool_calls = self
                .calls
                .finish(self.completion.finish.as_deref(), self.malformed)?;
        }
        self.completion.details = self.details.blocks;
        Ok(self.completion)
    }

    fn consume(
        &mut self,
        frame: &str,
        at_end: bool,
        deltas: &mut Deltas,
        fail: &Failure,
    ) -> Result<bool, Fault> {
        // llama.cpp refuses a streamed request with HTTP 200 and an `error:` event.
        if let Some(line) = frame.split('\n').find(|field| field.starts_with("error:")) {
            let event = line["error:".len()..].trim();
            let error = crate::json_input::from_str::<Value>(event).unwrap_or(Value::Null);
            return Err(match error["code"].as_u64().map(u16::try_from) {
                Some(Ok(code)) => fail(code, &json!({"error": error}).to_string()),
                _ => Fault::protocol(format!(
                    "provider returned a streaming error: {}",
                    slice_utf16(event, 200)
                )),
            });
        }
        let Some(data) = frame_data(frame) else {
            return Ok(false);
        };
        if data == "[DONE]" {
            return Ok(true);
        }
        let Ok(chunk) = crate::json_input::from_str::<Value>(&data) else {
            // A tail left when the socket closed is an incomplete frame, not a malformed one.
            self.malformed |= !at_end;
            return Ok(false);
        };
        if let Some(fault) = completion_error(&chunk, "streaming completion error") {
            return Err(fault);
        }
        let choice = chunk["choices"].as_array().and_then(|choices| {
            choices
                .iter()
                .find(|row| row.get("index").is_none_or(|index| index == 0))
        });
        let null = Value::Null;
        let delta = choice.map_or(&null, |choice| &choice["delta"]);
        self.saw_choice |= delta.is_object();
        self.calls.add(&delta["tool_calls"], true)?;
        self.calls.add_legacy(&delta["function_call"]);
        self.details.add(&delta["reasoning_details"], true)?;
        if let Some(reason) = choice
            .and_then(|choice| choice["finish_reason"].as_str())
            .filter(|reason| !reason.is_empty())
        {
            self.completion.finish = Some(reason.to_owned());
        }
        let part = match &delta["reasoning_content"] {
            Value::Null => delta["reasoning"].as_str(),
            part => part.as_str(),
        };
        if let Some(part) = part {
            self.completion.protocol_reasoning.push_str(part);
            if self.reading.reasoning && !part.is_empty() {
                self.completion.reasoning.push_str(part);
                deltas(part, true);
            }
        }
        let content = self.reading.content(&delta["content"]);
        if !content.is_empty() {
            self.completion.text.push_str(&content);
            deltas(&content, false);
        }
        if let Some(usage) = completion_usage(&chunk) {
            self.completion.usage = Some(usage);
        }
        Ok(false)
    }
}

/// A streamed Responses API reply.
pub(super) struct ResponsesStream {
    reading: Reading,
    frames: Frames,
    completion: Completion,
    calls: ToolCalls,
    text_item: Value,
    summary_part: String,
    streamed: HashSet<String>,
    done: BTreeMap<u64, Value>,
    finished_items: HashSet<String>,
    ended: bool,
}

fn parts(parts: &Value, fields: &[&str]) -> String {
    parts
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|part| fields.iter().find_map(|field| part[*field].as_str()))
        .collect()
}

impl ResponsesStream {
    pub fn new(reading: Reading) -> Self {
        Self {
            reading,
            frames: Frames::new(MAX_RESPONSES_FRAME),
            completion: Completion::default(),
            calls: ToolCalls::default(),
            text_item: Value::Null,
            summary_part: String::new(),
            streamed: HashSet::new(),
            done: BTreeMap::new(),
            finished_items: HashSet::new(),
            ended: false,
        }
    }

    pub fn push(
        &mut self,
        bytes: &[u8],
        deltas: &mut Deltas,
        fail: &Failure,
    ) -> Result<bool, Fault> {
        let text = self.frames.decode(bytes);
        for frame in self.frames.push(&text)? {
            if self.consume(&frame, deltas, fail)? {
                self.ended = true;
                break;
            }
        }
        Ok(self.ended)
    }

    pub fn end(&mut self, deltas: &mut Deltas, fail: &Failure) -> Result<(), Fault> {
        // A complete final event is kept when only the blank separator is missing.
        if !self.ended && self.frames.tail().ends_with('\n') {
            for frame in self.frames.end()? {
                if self.consume(&frame, deltas, fail)? {
                    self.ended = true;
                    break;
                }
            }
        }
        if self.ended {
            Ok(())
        } else {
            Err(Fault::protocol("Stream ended before completion"))
        }
    }

    pub fn finish(mut self) -> Result<Completion, Fault> {
        self.completion.tool_calls = self
            .calls
            .finish(self.completion.finish.as_deref(), false)?;
        self.completion.output = self.done.into_values().collect();
        Ok(self.completion)
    }

    fn say(&mut self, delta: &str, item: &Value, deltas: &mut Deltas) {
        if delta.is_empty() {
            return;
        }
        let gap = !self.completion.text.is_empty() && *item != self.text_item;
        let piece = format!("{}{delta}", if gap { "\n\n" } else { "" });
        self.text_item = item.clone();
        self.completion.text.push_str(&piece);
        deltas(&piece, false);
    }

    fn think(&mut self, delta: &str, part: String, deltas: &mut Deltas) {
        if delta.is_empty() || !self.reading.reasoning {
            return;
        }
        let gap = !self.completion.reasoning.is_empty() && part != self.summary_part;
        let piece = format!("{}{delta}", if gap { "\n\n" } else { "" });
        self.summary_part = part;
        self.completion.reasoning.push_str(&piece);
        deltas(&piece, true);
    }

    fn finish_item(
        &mut self,
        item: &Value,
        position: u64,
        deltas: &mut Deltas,
    ) -> Result<(), Fault> {
        self.done.insert(position, item.clone());
        let id = item["id"].as_str();
        if let Some(id) = id {
            self.finished_items.insert(id.to_owned());
        }
        let unstreamed = !self.streamed.contains(&item["id"].to_string());
        match item["type"].as_str() {
            Some("function_call") => {
                let index = self.calls.len();
                self.calls.add(
                    &json!([{"index": index, "id": item["call_id"], "type": "function",
                        "function": {"name": item["name"], "arguments": item["arguments"]}}]),
                    true,
                )?;
            }
            Some("message") if unstreamed => {
                let text = parts(&item["content"], &["text", "refusal"]);
                self.say(&text, &item["id"], deltas);
            }
            Some("reasoning") if unstreamed => {
                let text = parts(&item["summary"], &["text"]);
                self.think(&text, format!("{}:0", item["id"]), deltas);
            }
            _ => {}
        }
        Ok(())
    }

    fn finished(&mut self, response: &Value, deltas: &mut Deltas) -> Result<(), Fault> {
        // Items the stream never finished join from the final output; one without an id only when nothing finished.
        let none = self.done.is_empty();
        for (position, item) in response["output"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let new = item["id"]
                .as_str()
                .map_or(none, |id| !self.finished_items.contains(id));
            if item.is_object() && !self.done.contains_key(&(position as u64)) && new {
                self.finish_item(item, position as u64, deltas)?;
            }
        }
        let used = &response["usage"];
        if used.is_object() {
            self.completion.usage = Some(Usage {
                input: used["input_tokens"].as_f64().unwrap_or(0.0),
                output: used["output_tokens"].as_f64().unwrap_or(0.0),
                cached_input: number(&used["input_tokens_details"]["cached_tokens"]),
            });
        }
        Ok(())
    }

    fn consume(&mut self, frame: &str, deltas: &mut Deltas, fail: &Failure) -> Result<bool, Fault> {
        let Some(data) = frame_data(frame) else {
            return Ok(false);
        };
        let event = crate::json_input::from_str::<Value>(&data)
            .map_err(|_| Fault::protocol("provider stream contained a malformed event"))?;
        let delta = event["delta"].as_str().unwrap_or_default();
        let failure = |error: &Value| {
            let status = match error["code"].as_str() {
                Some("rate_limit_exceeded") => 429,
                Some("server_error") => 500,
                _ => 400,
            };
            let error = if error.is_object() {
                error.clone()
            } else {
                json!({"message": "unknown error"})
            };
            fail(status, &json!({"error": error}).to_string())
        };
        match event["type"].as_str() {
            Some("response.output_text.delta" | "response.refusal.delta") => {
                self.streamed.insert(event["item_id"].to_string());
                self.say(delta, &event["item_id"], deltas);
            }
            Some("response.reasoning_summary_text.delta") => {
                self.streamed.insert(event["item_id"].to_string());
                let part = format!("{}:{}", event["item_id"], event["summary_index"]);
                self.think(delta, part, deltas);
            }
            Some("response.output_item.done") if event["item"].is_object() => {
                let position = event["output_index"]
                    .as_u64()
                    .unwrap_or(self.done.len() as u64);
                self.finish_item(&event["item"], position, deltas)?;
            }
            Some("response.completed") => {
                self.finished(&event["response"], deltas)?;
                let reason = if self.calls.len() > 0 {
                    "tool_calls"
                } else {
                    "stop"
                };
                self.completion.finish = Some(reason.into());
                return Ok(true);
            }
            Some("response.incomplete") => {
                self.finished(&event["response"], deltas)?;
                let reason = match event["response"]["incomplete_details"]["reason"].as_str() {
                    Some("max_output_tokens") => "length",
                    Some(reason) => reason,
                    None => "incomplete",
                };
                self.completion.finish = Some(reason.into());
                return Ok(true);
            }
            Some("response.failed") => return Err(failure(&event["response"]["error"])),
            Some("error") => return Err(failure(&event)),
            _ => {}
        }
        Ok(false)
    }
}

fn input_items(message: &Value) -> Vec<Value> {
    let role = message["role"].as_str().unwrap_or_default();
    if role == "system" {
        return Vec::new();
    }
    if role == "tool" {
        return vec![
            json!({"type": "function_call_output", "call_id": message["tool_call_id"],
            "output": message["content"]}),
        ];
    }
    let mut items = Vec::new();
    match &message["content"] {
        Value::String(text) if !text.is_empty() => {
            items.push(json!({"role": role, "content": text}));
        }
        _ => {}
    }
    for call in message["tool_calls"].as_array().into_iter().flatten() {
        items.push(json!({"type": "function_call", "call_id": call["id"],
            "name": call["function"]["name"], "arguments": call["function"]["arguments"]}));
    }
    items
}

/// The Responses request of a turn's Chat-shaped messages. `output` holds, per message index, what the model itself
/// answered, which goes back untouched.
pub(super) fn responses_request(
    model: &str,
    messages: &[Value],
    output: &BTreeMap<usize, Vec<Value>>,
    tools: &[Value],
    summaries: bool,
) -> Map<String, Value> {
    let instructions: Vec<&str> = messages
        .iter()
        .filter(|message| message["role"] == "system")
        .filter_map(|message| message["content"].as_str())
        .collect();
    let instructions = instructions.join("\n\n");
    let mut body = Map::new();
    body.insert("model".into(), json!(model));
    body.insert("stream".into(), json!(true));
    body.insert("store".into(), json!(false));
    if !instructions.is_empty() {
        body.insert("instructions".into(), json!(instructions));
    }
    let input: Vec<Value> = messages
        .iter()
        .enumerate()
        .flat_map(|(index, message)| match output.get(&index) {
            Some(items) if message["role"] != "system" => items.clone(),
            _ => input_items(message),
        })
        .collect();
    body.insert("input".into(), json!(input));
    if summaries {
        body.insert("reasoning".into(), json!({"summary": "auto"}));
    }
    let tools: Vec<Value> = tools
        .iter()
        .map(|tool| {
            let function = &tool["function"];
            json!({"type": "function", "name": function["name"], "description": function["description"],
                "parameters": function["parameters"], "strict": false})
        })
        .collect();
    body.insert("tools".into(), json!(tools));
    body
}
