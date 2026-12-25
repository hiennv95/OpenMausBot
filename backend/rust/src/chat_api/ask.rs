//! The `ask_user` tool. Pinned Node: `shared/ask-question.ts`.
use super::text::{slice_utf16, trim};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

pub(super) const TOOL: &str = "ask_user";
const MAX_QUESTIONS: usize = 6;
const MAX_OPTIONS: usize = 12;
const MAX_QUESTION_TEXT: usize = 8_000;
const MAX_LABEL: usize = 120;
const MAX_DESCRIPTION: usize = 400;

pub(super) fn definition() -> Value {
    let option = json!({"type": "object", "properties": {"label": {"type": "string"}, "description": {"type": "string"}},
        "required": ["label"], "additionalProperties": false});
    let question = json!({"type": "object", "properties": {
        "question": {"type": "string", "description": "The question to show the person."},
        "header": {"type": "string", "description": "A short label for the question's tab."},
        "multiSelect": {"type": "boolean", "description": "Whether several options may be picked."},
        "options": {"type": "array", "maxItems": MAX_OPTIONS,
            "description": "Suggested answers; the person may always write their own.", "items": option}},
        "required": ["question"], "additionalProperties": false});
    json!({"type": "function", "function": {
        "name": TOOL,
        "description": "Ask the person questions when the decision is theirs. Offer concrete options where they exist; they can always answer in their own words. Ask up to six questions in one call rather than one at a time.",
        "parameters": {"type": "object", "properties": {"questions": {"type": "array", "minItems": 1,
            "maxItems": MAX_QUESTIONS, "items": question}}, "required": ["questions"], "additionalProperties": false}}})
}

/// `parseAskQuestions`, with every shown string passed through `safe` as `redactAskQuestions` does.
pub(super) fn parse(
    args: &Map<String, Value>,
    safe: &dyn Fn(&str) -> String,
) -> Option<Vec<Value>> {
    let text = |value: &Value, limit: usize| {
        let cut = slice_utf16(trim(value.as_str()?), limit);
        let cut = trim(&cut).to_owned();
        (!cut.is_empty()).then_some(cut)
    };
    let mut questions = Vec::new();
    for raw in args.get("questions")?.as_array()? {
        let Some(question) = raw
            .as_object()
            .and_then(|_| text(&raw["question"], MAX_QUESTION_TEXT))
        else {
            continue;
        };
        let mut options = Vec::new();
        let mut seen = HashSet::new();
        for raw in raw["options"].as_array().into_iter().flatten() {
            let (label, description) = if raw.is_string() {
                (text(raw, MAX_LABEL), None)
            } else {
                (
                    text(&raw["label"], MAX_LABEL),
                    text(&raw["description"], MAX_DESCRIPTION),
                )
            };
            let Some(label) = label.filter(|label| seen.insert(label.clone())) else {
                continue;
            };
            let mut option = json!({"label": safe(&label)});
            if let Some(description) = description {
                option["description"] = json!(safe(&description));
            }
            options.push(option);
            if options.len() == MAX_OPTIONS {
                break;
            }
        }
        let mut entry = Map::new();
        entry.insert("question".into(), json!(safe(&question)));
        if let Some(header) = text(&raw["header"], MAX_LABEL) {
            entry.insert("header".into(), json!(safe(&header)));
        }
        if raw["multiSelect"] == true {
            entry.insert("multiSelect".into(), json!(true));
        }
        let fixed = raw["custom"] == false && !options.is_empty();
        entry.insert("options".into(), Value::Array(options));
        if fixed {
            entry.insert("custom".into(), json!(false));
        }
        questions.push(Value::Object(entry));
        if questions.len() == MAX_QUESTIONS {
            break;
        }
    }
    (!questions.is_empty()).then_some(questions)
}

pub(super) fn summary(questions: &[Value]) -> String {
    let first = questions
        .first()
        .and_then(|question| question["question"].as_str())
        .unwrap_or_default();
    match questions.len().saturating_sub(1) {
        0 => first.to_owned(),
        1 => format!("{first} (+1 more question)"),
        rest => format!("{first} (+{rest} more questions)"),
    }
}

/// The labels a client that only renders choices can offer.
pub(super) fn choices(questions: &[Value]) -> Option<Vec<Value>> {
    let [only] = questions else {
        return None;
    };
    let options = only["options"].as_array()?;
    (only["multiSelect"] != true && options.len() >= 2).then(|| {
        options
            .iter()
            .map(|option| option["label"].clone())
            .collect()
    })
}
