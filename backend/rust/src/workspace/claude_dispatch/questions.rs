//! The questions a bot puts to the person, from Claude's `AskUserQuestion` and from the in-process `ogb` server's
//! `ask_user` tool. The payload is bot-authored: it is read into a fixed shape and capped, never passed through.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use super::asks::{js_trim, utf16_prefix};

const MAX_QUESTIONS: usize = 6;
const MAX_OPTIONS: usize = 12;
const MAX_QUESTION_TEXT: usize = 8_000;
const MAX_LABEL: usize = 120;
const MAX_DESCRIPTION: usize = 400;
const MAX_CHOICES: usize = 5;
const MAX_ASK_USER_QUESTIONS: usize = 4;
const JSON_ANSWERS: &str = "The user answered your questions.\n\nAnswers (JSON):\n";

pub(super) const ASK_USER_TOOL: &str = "ask_user";
pub(super) const UNANSWERABLE: &str = "OpenMausBot: this AskUserQuestion call had no answerable question (each one needs question text), so nobody was shown it. Ask again with a well-formed call, or continue without it.";
pub(super) const NEEDS_QUESTION: &str =
    "ask_user needs question, or questions with question text in each.";
pub(super) const INVALID_ARGUMENTS: &str =
    "ask_user was called with arguments that do not match its input schema.";
const NO_ANSWER: &str = "No answer was given — use your best judgment.";

fn text(value: &Value, limit: usize) -> Option<String> {
    let trimmed = js_trim(value.as_str()?);
    (!trimmed.is_empty()).then(|| js_trim(utf16_prefix(trimmed, limit)).to_owned())
}

fn option(value: &Value) -> Option<Value> {
    if value.is_string() {
        return Some(json!({ "label": text(value, MAX_LABEL)? }));
    }
    let mut option = json!({ "label": text(&value["label"], MAX_LABEL)? });
    if let Some(description) = text(&value["description"], MAX_DESCRIPTION) {
        option["description"] = json!(description);
    }
    Some(option)
}

fn question(value: &Value) -> Option<Value> {
    let asked = text(&value["question"], MAX_QUESTION_TEXT)?;
    let mut seen = HashSet::new();
    let options: Vec<_> = value["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(option)
        .filter(|option| seen.insert(option["label"].to_string()))
        .take(MAX_OPTIONS)
        .collect();
    let mut question = Map::new();
    question.insert("question".into(), json!(asked));
    if let Some(header) = text(&value["header"], MAX_LABEL) {
        question.insert("header".into(), json!(header));
    }
    if value["multiSelect"] == true {
        question.insert("multiSelect".into(), json!(true));
    }
    if value["custom"] == false && !options.is_empty() {
        question.insert("custom".into(), json!(false));
    }
    question.insert("options".into(), Value::Array(options));
    Some(Value::Object(question))
}

/// None when `input.questions` holds nothing that can be answered.
pub(super) fn parse(input: &Value) -> Option<Vec<Value>> {
    let questions: Vec<_> = input["questions"]
        .as_array()?
        .iter()
        .filter_map(question)
        .take(MAX_QUESTIONS)
        .collect();
    (!questions.is_empty()).then_some(questions)
}

fn is_option(value: &Value) -> bool {
    value.is_string()
        || value["label"].is_string() && optional(value, "description", Value::is_string)
}

fn optional(value: &Value, name: &str, fits: fn(&Value) -> bool) -> bool {
    value.get(name).is_none_or(fits)
}

fn is_options(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|rows| rows.iter().all(is_option))
}

/// The input schema the `ask_user` tool advertises.
pub(super) fn valid(arguments: &Value) -> bool {
    let is_question = |row: &Value| {
        row["question"].is_string()
            && optional(row, "header", Value::is_string)
            && optional(row, "options", is_options)
            && optional(row, "multiSelect", Value::is_boolean)
    };
    arguments.is_object()
        && optional(arguments, "question", Value::is_string)
        && optional(arguments, "choices", is_options)
        && optional(arguments, "multiSelect", Value::is_boolean)
        && arguments.get("questions").is_none_or(|rows| {
            rows.as_array().is_some_and(|rows| {
                rows.len() <= MAX_ASK_USER_QUESTIONS && rows.iter().all(is_question)
            })
        })
}

/// What one `ask_user` call puts on its card.
pub(super) struct AskUser {
    /// The questions, when the call sent several or one with several picks.
    pub(super) several: Option<Vec<Value>>,
    pub(super) question: String,
    /// One-tap answers for a single question.
    pub(super) choices: Option<Vec<String>>,
}

pub(super) fn ask_user(arguments: &Value) -> Option<AskUser> {
    let several = match arguments["questions"].as_array() {
        Some(rows) if !rows.is_empty() => parse(arguments),
        _ if arguments["multiSelect"] == true && arguments["question"] != "" => {
            parse(&json!({ "questions": [{
                "question": arguments["question"], "multiSelect": true,
                "options": arguments["choices"].as_array().cloned().unwrap_or_default(),
            }] }))
        }
        _ => None,
    };
    let question = arguments["question"]
        .as_str()
        .or_else(|| several.as_ref()?.first()?["question"].as_str())
        .filter(|question| !question.is_empty())?
        .to_owned();
    let choices = match &several {
        Some(questions) => option_choices(questions),
        None => choices(&arguments["choices"]),
    };
    Some(AskUser {
        several,
        question,
        choices,
    })
}

fn choices(value: &Value) -> Option<Vec<String>> {
    let mut seen = HashSet::new();
    let choices: Vec<_> = value
        .as_array()?
        .iter()
        .filter_map(|row| text(if row.is_string() { row } else { &row["label"] }, MAX_LABEL))
        .filter(|label| seen.insert(label.clone()))
        .take(MAX_CHOICES)
        .collect();
    (!choices.is_empty()).then_some(choices)
}

/// One single-pick question with at least two options can be answered from a plain list.
pub(super) fn option_choices(questions: &[Value]) -> Option<Vec<String>> {
    let [only] = questions else { return None };
    let options = only["options"].as_array()?;
    (only["multiSelect"] != true && options.len() >= 2).then(|| {
        options
            .iter()
            .filter_map(|option| option["label"].as_str().map(str::to_owned))
            .collect()
    })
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

/// The card sends one text for the whole set, with each question's own text beside its answer.
pub(super) fn answers(message: &str, questions: &[Value]) -> Map<String, Value> {
    let mut asked = HashSet::new();
    let mut repeated = HashSet::new();
    for question in questions.iter().filter_map(|row| row["question"].as_str()) {
        if !asked.insert(question) {
            repeated.insert(question);
        }
    }
    let usable = |question: &str| asked.contains(question) && !repeated.contains(question);
    let mut answers = Map::new();
    if let Some(body) = message.strip_prefix(JSON_ANSWERS) {
        let Ok(pairs) = serde_json::from_str::<Vec<(String, String)>>(body) else {
            return answers;
        };
        for (question, answer) in pairs {
            if usable(&question) && !js_trim(&answer).is_empty() {
                answers.insert(question, json!(answer));
            }
        }
        return answers;
    }
    let blocks = blocks(message);
    for (question, answer) in &blocks {
        let (question, answer) = (js_trim(question), js_trim(answer));
        if usable(question) && !answer.is_empty() {
            answers.insert(question.to_owned(), json!(answer));
        }
    }
    // Text with no block answers a lone question.
    if answers.is_empty()
        && blocks.is_empty()
        && let [only] = questions
        && let Some(question) = only["question"].as_str()
        && !js_trim(message).is_empty()
    {
        answers.insert(question.to_owned(), json!(js_trim(message)));
    }
    answers
}

/// `Q: …\nA: …` blocks, each running to the next one.
fn blocks(message: &str) -> Vec<(&str, &str)> {
    const NEXT: &str = "\n\nQ: ";
    let mut found = Vec::new();
    let mut rest = message
        .strip_prefix("Q: ")
        .or_else(|| message.split_once(NEXT).map(|(_, block)| block));
    while let Some(block) = rest {
        let first = block.chars().next().map_or(0, char::len_utf8);
        let Some(split) = block[first..].find("\nA: ").map(|at| at + first) else {
            break;
        };
        let answer = &block[split + 4..];
        let end = answer.find(NEXT).unwrap_or(answer.len());
        found.push((&block[..split], &answer[..end]));
        rest = answer.get(end + NEXT.len()..);
    }
    found
}

/// What `ask_user` returns to the model.
pub(super) fn reply_text(message: Option<&str>, several: Option<&[Value]>) -> String {
    let message = message.filter(|message| !message.is_empty());
    let plain = || message.unwrap_or(NO_ANSWER).to_owned();
    let (Some(questions), Some(message)) = (several, message) else {
        return plain();
    };
    let answers = answers(message, questions);
    let answered = |question: &Value| {
        question["question"]
            .as_str()
            .and_then(|asked| answers.get(asked))
            .and_then(Value::as_str)
    };
    if let [only] = questions {
        return answered(only).map_or_else(plain, str::to_owned);
    }
    questions
        .iter()
        .map(|question| {
            format!(
                "{}: {}",
                question["question"].as_str().unwrap_or_default(),
                answered(question).unwrap_or("(no answer)")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_read_back_by_question_text() {
        let two = parse(&json!({"questions": [{"question": "A?"}, {"question": "B?"}]})).unwrap();
        let read = |message: &str| Value::Object(answers(message, &two));
        assert_eq!(
            read("preamble\n\nQ: A?\nA: one\n\nstill one\n\nQ: B?\nA: two"),
            json!({"A?": "one\n\nstill one", "B?": "two"})
        );
        assert_eq!(read("Q: A?\nA: \n\nQ: B?\nA: two"), json!({"B?": "two"}));
        assert_eq!(read("Q: C?\nA: three"), json!({}));
        assert_eq!(read("free text"), json!({}));
        let one = &two[..1];
        assert_eq!(
            Value::Object(answers("  free text  ", one)),
            json!({"A?": "free text"})
        );
        let same = parse(&json!({"questions": [{"question": "A?"}, {"question": "A?"}]})).unwrap();
        assert_eq!(Value::Object(answers("Q: A?\nA: one", &same)), json!({}));
    }
}
