//! The questions Codex asks the person (`item/tool/requestUserInput`, async questions) and their answers.
use super::text::{slice_utf16, trim};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

const MAX_QUESTIONS: usize = 6;
const MAX_OPTIONS: usize = 12;
const MAX_QUESTION_TEXT: usize = 8_000;
const MAX_LABEL: usize = 120;
const MAX_DESCRIPTION: usize = 400;
const MAX_QUESTION_ID: usize = 200;
const ANSWER_PREAMBLE: &str = "The user answered your questions.";

pub(super) struct Question {
    pub question: String,
    pub header: Option<String>,
    pub multi_select: bool,
    pub options: Vec<(String, Option<String>)>,
    pub custom_off: bool,
    pub optional: bool,
}

impl Question {
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("question".into(), json!(self.question));
        if let Some(header) = &self.header {
            out.insert("header".into(), json!(header));
        }
        if self.optional {
            out.insert("optional".into(), json!(true));
        }
        if self.multi_select {
            out.insert("multiSelect".into(), json!(true));
        }
        out.insert(
            "options".into(),
            Value::Array(
                self.options
                    .iter()
                    .map(|(label, description)| match description {
                        Some(description) => json!({"label": label, "description": description}),
                        None => json!({"label": label}),
                    })
                    .collect(),
            ),
        );
        if self.custom_off {
            out.insert("custom".into(), json!(false));
        }
        Value::Object(out)
    }
}

pub(super) struct Protocol {
    pub id: String,
    pub question: Question,
}

fn text(value: &Value, limit: usize) -> Option<String> {
    let trimmed = trim(value.as_str()?);
    if trimmed.is_empty() {
        return None;
    }
    let cut = slice_utf16(trimmed, limit);
    Some(trim(&cut).to_owned())
}

fn option(value: &Value) -> Option<(String, Option<String>)> {
    if value.is_string() {
        return text(value, MAX_LABEL).map(|label| (label, None));
    }
    let record = value.as_object()?;
    let label = text(record.get("label")?, MAX_LABEL)?;
    let description = record
        .get("description")
        .and_then(|d| text(d, MAX_DESCRIPTION));
    Some((label, description))
}

fn parse_question(value: &Value) -> Option<Question> {
    let record = value.as_object()?;
    let question = text(record.get("question")?, MAX_QUESTION_TEXT)?;
    let mut options: Vec<(String, Option<String>)> = Vec::new();
    let mut seen = HashSet::new();
    if let Some(raw) = record.get("options").and_then(Value::as_array) {
        for item in raw {
            let Some(parsed) = option(item) else { continue };
            if !seen.insert(parsed.0.clone()) {
                continue;
            }
            options.push(parsed);
            if options.len() == MAX_OPTIONS {
                break;
            }
        }
    }
    Some(Question {
        question,
        header: record.get("header").and_then(|h| text(h, MAX_LABEL)),
        multi_select: record.get("multiSelect") == Some(&Value::Bool(true)),
        custom_off: record.get("custom") == Some(&Value::Bool(false)) && !options.is_empty(),
        options,
        optional: false,
    })
}

fn parse_questions<'a>(entries: impl Iterator<Item = &'a Value>) -> Vec<Question> {
    let mut questions = Vec::new();
    for raw in entries {
        let Some(question) = parse_question(raw) else {
            continue;
        };
        questions.push(question);
        if questions.len() == MAX_QUESTIONS {
            break;
        }
    }
    questions
}

/// `parseProtocolAskQuestions`: entries with their own string ids; a repeated id fails the whole request.
pub(super) fn parse_protocol(entries: &Value) -> Option<Vec<Protocol>> {
    let mut parsed = Vec::new();
    let mut seen = HashSet::new();
    for raw in entries.as_array()? {
        if !raw.is_object() {
            continue;
        }
        let question = parse_question(raw);
        let id = raw["id"]
            .as_str()
            .filter(|id| !trim(id).is_empty() && id.encode_utf16().count() <= MAX_QUESTION_ID);
        let (Some(question), Some(id)) = (question, id) else {
            continue;
        };
        if !seen.insert(id.to_owned()) {
            return None;
        }
        parsed.push(Protocol {
            id: id.to_owned(),
            question,
        });
        if parsed.len() == MAX_QUESTIONS {
            break;
        }
    }
    (!parsed.is_empty()).then_some(parsed)
}

/// `parseAsyncQuestions`: `{title, options}` entries; none unless one offers an option.
pub(super) fn parse_async(entries: &Value) -> Option<Vec<Question>> {
    let rows: Vec<Value> = entries
        .as_array()?
        .iter()
        .map(|entry| match entry.as_object() {
            Some(entry) => json!({"question": entry.get("title"), "options": entry.get("options")}),
            None => Value::Null,
        })
        .collect();
    let questions = parse_questions(rows.iter());
    (!questions.is_empty() && questions.iter().any(|q| !q.options.is_empty())).then_some(questions)
}

pub(super) fn summary(questions: &[&Question]) -> String {
    let first = questions.first().map_or("", |q| q.question.as_str());
    let rest = questions.len().saturating_sub(1);
    if rest > 0 {
        format!(
            "{first} (+{rest} more question{})",
            if rest > 1 { "s" } else { "" }
        )
    } else {
        first.to_owned()
    }
}

pub(super) fn choices(questions: &[&Question]) -> Option<Vec<String>> {
    let [only] = questions else { return None };
    (!only.multi_select && only.options.len() >= 2).then(|| {
        only.options
            .iter()
            .map(|(label, _)| label.clone())
            .collect()
    })
}

/// The `Q: …\nA: …` blocks of a reply, as `/(?:^|\n\n)Q: ([\s\S]+?)\nA: ([\s\S]*?)(?=\n\nQ: |$)/g` finds them.
fn blocks(message: &str) -> Vec<(&str, &str)> {
    let mut found = Vec::new();
    let mut pos = 0;
    let mut start_ok = true;
    loop {
        let candidate = if start_ok && pos == 0 && message.starts_with("Q: ") {
            Some((0, 3))
        } else {
            message[pos..]
                .match_indices("\n\nQ: ")
                .next()
                .map(|(at, _)| (pos + at, pos + at + 5))
        };
        start_ok = false;
        let Some((start, header_end)) = candidate else {
            return found;
        };
        let first = message[header_end..]
            .chars()
            .next()
            .map_or(0, char::len_utf8);
        let answer_marker = (first > 0)
            .then(|| message[header_end + first..].find("\nA: "))
            .flatten()
            .map(|at| header_end + first + at);
        let Some(marker) = answer_marker else {
            pos = start + message[start..].chars().next().map_or(1, char::len_utf8);
            continue;
        };
        let answer_start = marker + 4;
        let end = message[answer_start..]
            .find("\n\nQ: ")
            .map_or(message.len(), |at| answer_start + at);
        found.push((&message[header_end..marker], &message[answer_start..end]));
        pos = end;
        if end == message.len() {
            return found;
        }
    }
}

/// `questionAnswersById`: one reply read back per question id.
pub(super) fn answers_by_id(message: &str, questions: &[Protocol]) -> Vec<(String, String)> {
    let mut by_text: HashMap<&str, &str> = HashMap::new();
    let mut ambiguous: HashSet<&str> = HashSet::new();
    for Protocol { id, question } in questions {
        if by_text.contains_key(question.question.as_str()) {
            ambiguous.insert(&question.question);
            continue;
        }
        by_text.insert(&question.question, id);
    }
    let mut answers: Vec<(String, String)> = Vec::new();
    let mut file =
        |id: &str, answer: String| match answers.iter_mut().find(|(known, _)| known == id) {
            Some((_, slot)) => *slot = answer,
            None => answers.push((id.to_owned(), answer)),
        };
    let json_prefix = format!("{ANSWER_PREAMBLE}\n\nAnswers (JSON):\n");
    if let Some(body) = message.strip_prefix(&json_prefix) {
        let Ok(Value::Array(pairs)) = crate::json_input::from_str::<Value>(body) else {
            return Vec::new();
        };
        let mut read = Vec::new();
        for pair in &pairs {
            match pair.as_array().map(Vec::as_slice) {
                Some([asked, answer]) if asked.is_string() && answer.is_string() => {
                    read.push((
                        asked.as_str().unwrap_or_default(),
                        answer.as_str().unwrap_or_default(),
                    ));
                }
                _ => return Vec::new(),
            }
        }
        for (asked, answer) in read {
            if let Some(id) = by_text.get(asked)
                && !ambiguous.contains(asked)
                && !trim(answer).is_empty()
            {
                file(id, answer.to_owned());
            }
        }
        return answers;
    }
    let read = blocks(message);
    for (asked, answer) in &read {
        let (asked, answer) = (trim(asked), trim(answer));
        if !ambiguous.contains(asked)
            && let Some(id) = by_text.get(asked)
            && !answer.is_empty()
        {
            file(id, answer.to_owned());
        }
    }
    let saw_block = !read.is_empty();
    if !answers.is_empty() {
        return answers;
    }
    if saw_block {
        return Vec::new();
    }
    let flat = trim(message);
    match questions {
        [only] if !flat.is_empty() => vec![(only.id.clone(), flat.to_owned())],
        _ => Vec::new(),
    }
}

/// `codexQuestionReply`: only the person's own reply is filed.
pub(super) fn question_reply(
    behavior: &str,
    message: Option<&str>,
    source: &str,
    questions: &[Protocol],
) -> Value {
    let mapped = match message {
        Some(message) if behavior == "answer" && source == "user" => {
            answers_by_id(message, questions)
        }
        _ => Vec::new(),
    };
    let mut answers = Map::new();
    for (id, answer) in mapped {
        answers.insert(id, json!({"answers": [answer]}));
    }
    json!({"answers": Value::Object(answers)})
}
