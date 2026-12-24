//! MCP elicitation forms and app-access approvals: the schema as a question card, and the card's answer as `accept` content.
use super::ask::{self, Protocol, Question};
use super::core::bounded_label;
use super::json::truthy;
use super::text::{slice_utf16, trim, utf16_len};
use regex::{Regex, RegexBuilder};
use serde_json::{Map, Number, Value, json};

const MAX_QUESTIONS: usize = 6;
const DISMISS: &str =
    "The user closed this question without answering. Use your best judgment and continue.";

static SECRET_FIELD: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
    Regex::new(r"(?i)token|secret|password|passwd|passphrase|credential|api[-_]?key|private[-_]?key|access[-_]?key")
        .expect("pattern")
});

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Number,
    Integer,
    Bool,
}

#[derive(Default)]
struct Limits {
    minimum: Option<f64>,
    maximum: Option<f64>,
    min_length: Option<f64>,
    max_length: Option<f64>,
    pattern: Option<Regex>,
}

struct Field {
    name: String,
    kind: Kind,
    choices: Option<Vec<String>>,
    limits: Limits,
}

pub(super) struct Form {
    fields: Vec<Field>,
    pub asks: Vec<Protocol>,
}

fn text(value: &Value) -> &str {
    value.as_str().map_or("", trim)
}

fn whole(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0
}

/// A flat pattern the card may run synchronously. Only what the `regex` crate reads exactly as JavaScript does is
/// kept: ASCII literals, `\d`, `\w`, escaped punctuation, and classes without negation; anything else declines the form.
/// In that crate `&&`, `--`, `~~` and an inner `[` have a meaning inside a class, and `\<` and `\>` are word boundaries.
fn pattern(pattern: &str) -> Option<Regex> {
    if utf16_len(pattern) > 200
        || pattern.contains(['(', ')', '|', '.'])
        || ["[^", "&&", "--", "~~"]
            .iter()
            .any(|odd| pattern.contains(odd))
        || !pattern.is_ascii()
    {
        return None;
    }
    let bytes = pattern.as_bytes();
    let mut unbounded = 0;
    let mut class = false;
    let mut escaping = false;
    for (at, byte) in bytes.iter().enumerate() {
        let escaped = escaping;
        escaping = *byte == b'\\' && !escaped;
        if matches!(byte, b'*' | b'+') && !escaped {
            unbounded += 1;
        }
        match byte {
            b'[' if !escaped && class => return None,
            b'[' if !escaped => class = true,
            b']' if !escaped => class = false,
            _ => {}
        }
        if escaping {
            match bytes.get(at + 1) {
                Some(b'd' | b'w') => {}
                Some(b'<' | b'>') => return None,
                Some(next) if next.is_ascii_punctuation() => {}
                _ => return None,
            }
        }
    }
    let mut rest = pattern;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        if let Some(close) = after.find('}')
            && let Some(digits) = after[..close].strip_suffix(',')
            && !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
        {
            unbounded += 1;
        }
        rest = after;
    }
    if unbounded > 1 {
        return None;
    }
    RegexBuilder::new(pattern).unicode(false).build().ok()
}

fn limits(field: &Value) -> Option<Limits> {
    let mut found = Limits::default();
    for (key, slot) in [
        ("minimum", &mut found.minimum),
        ("maximum", &mut found.maximum),
    ] {
        if let Some(raw) = field.get(key) {
            *slot = Some(raw.as_f64().filter(|n| n.is_finite())?);
        }
    }
    for (key, slot) in [
        ("minLength", &mut found.min_length),
        ("maxLength", &mut found.max_length),
    ] {
        if let Some(raw) = field.get(key) {
            *slot = Some(raw.as_f64().filter(|n| whole(*n) && *n >= 0.0)?);
        }
    }
    if let Some(raw) = field.get("pattern") {
        found.pattern = Some(pattern(raw.as_str()?)?);
    }
    Some(found)
}

fn options(labels: &[String], base: Question) -> Question {
    Question {
        options: labels.iter().map(|label| (label.clone(), None)).collect(),
        custom_off: true,
        ..base
    }
}

/// `elicitationForm`: the flat schema as questions, or None when it is outside what a card can collect.
pub(super) fn form(schema: &Value) -> Option<Form> {
    let properties = schema.get("properties")?.as_object()?;
    if properties.is_empty() || properties.len() > MAX_QUESTIONS {
        return None;
    }
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if required.iter().any(|name| !properties.contains_key(*name)) {
        return None;
    }
    let mut fields = Vec::new();
    let mut asks = Vec::new();
    for (name, raw) in properties {
        if trim(name).is_empty()
            || matches!(name.as_str(), "__proto__" | "constructor" | "prototype")
            || SECRET_FIELD.is_match(name)
        {
            return None;
        }
        let field = raw.as_object().map(|_| raw)?;
        if ["oneOf", "anyOf", "allOf", "$ref", "properties", "items"]
            .iter()
            .any(|key| field.get(*key).is_some_and(truthy))
        {
            return None;
        }
        if field["writeOnly"] == json!(true) || SECRET_FIELD.is_match(text(&field["format"])) {
            return None;
        }
        let limits = limits(field)?;
        let description = text(&field["description"]);
        let header = slice_utf16(text(&field["title"]), 120);
        let base = Question {
            question: if description.is_empty() {
                name.clone()
            } else {
                format!("{name}: {description}")
            },
            header: (!header.is_empty()).then_some(header),
            multi_select: false,
            options: Vec::new(),
            custom_off: false,
            optional: !required.contains(&name.as_str()),
        };
        let kind = field["type"].as_str();
        let (kind, choices, question) = match kind {
            Some("boolean") => {
                let choices = vec!["true".to_owned(), "false".to_owned()];
                let question = options(&choices, base);
                (Kind::Bool, Some(choices), question)
            }
            Some("number") => (Kind::Number, None, base),
            Some("integer") => (Kind::Integer, None, base),
            Some("string") => match field["enum"].as_array() {
                Some(all) => {
                    let choices: Vec<String> = all
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect();
                    let trimmed: std::collections::HashSet<&str> =
                        choices.iter().map(|c| trim(c)).collect();
                    if choices.is_empty()
                        || choices.len() != all.len()
                        || trimmed.len() != choices.len()
                    {
                        return None;
                    }
                    let question = options(&choices, base);
                    (Kind::Text, Some(choices), question)
                }
                None => (Kind::Text, None, base),
            },
            _ => return None,
        };
        asks.push(Protocol {
            id: question.question.clone(),
            question,
        });
        fields.push(Field {
            name: name.clone(),
            kind,
            choices,
            limits,
        });
    }
    let distinct: std::collections::HashSet<&str> =
        asks.iter().map(|ask| ask.id.as_str()).collect();
    (distinct.len() == asks.len()).then_some(Form { fields, asks })
}

/// JavaScript `Number(text)`.
fn js_number(answer: &str) -> f64 {
    let answer = trim(answer);
    if answer.is_empty() {
        return 0.0;
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ] {
        if let Some(digits) = answer.strip_prefix(prefix) {
            let value = digits.chars().try_fold(0.0, |sum, c| {
                c.to_digit(radix)
                    .map(|d| sum * f64::from(radix) + f64::from(d))
            });
            return if digits.is_empty() {
                f64::NAN
            } else {
                value.unwrap_or(f64::NAN)
            };
        }
    }
    let numeric = answer
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E'));
    if numeric {
        answer.parse().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    }
}

fn number_value(value: f64) -> Value {
    if whole(value) && value.abs() < 9e15 {
        json!(value as i64)
    } else {
        Number::from_f64(value).map_or(Value::Null, Value::Number)
    }
}

fn within(field: &Field, value: &Value) -> bool {
    let limits = &field.limits;
    match value {
        Value::Number(number) => {
            let value = number.as_f64().unwrap_or(f64::NAN);
            limits.minimum.is_none_or(|min| value >= min)
                && limits.maximum.is_none_or(|max| value <= max)
        }
        Value::String(value) => {
            let length = value.chars().count() as f64;
            limits.min_length.is_none_or(|min| length >= min)
                && limits.max_length.is_none_or(|max| length <= max)
                && limits
                    .pattern
                    .as_ref()
                    .is_none_or(|pattern| pattern.is_match(value))
        }
        _ => true,
    }
}

fn value_of(field: &Field, answer: &str) -> Option<Value> {
    let value = match field.kind {
        Kind::Bool => match answer {
            "true" => json!(true),
            "false" => json!(false),
            _ => return None,
        },
        Kind::Text => match &field.choices {
            None => json!(answer),
            Some(choices) => {
                let mut matches = choices.iter().filter(|choice| trim(choice) == answer);
                let (first, second) = (matches.next()?, matches.next());
                if second.is_some() {
                    return None;
                }
                json!(first)
            }
        },
        Kind::Number | Kind::Integer => {
            let value = js_number(answer);
            if !value.is_finite() || (field.kind == Kind::Integer && !whole(value)) {
                return None;
            }
            number_value(value)
        }
    };
    within(field, &value).then_some(value)
}

/// `elicitationContent`: the `accept` content for a card's answer, or None when a required field is unanswered or malformed.
pub(super) fn content(form: &Form, message: Option<&str>) -> Option<Map<String, Value>> {
    let message = message.filter(|message| !message.is_empty() && *message != DISMISS)?;
    let answers = ask::answers_by_id(message, &form.asks);
    let mut content = Map::new();
    for (field, ask) in form.fields.iter().zip(&form.asks) {
        let Some((_, answer)) = answers.iter().find(|(id, _)| *id == ask.id) else {
            if ask.question.optional {
                continue;
            }
            return None;
        };
        content.insert(field.name.clone(), value_of(field, answer)?);
    }
    Some(content)
}

/// A schema-backed app-access approval: the app's name, what the card says, and the `accept` content that allows it once.
pub(super) struct AppApproval {
    pub tool: String,
    pub summary: String,
    pub summary_code: Option<&'static str>,
    pub allow: Value,
}

fn ordinary_approval(value: &str) -> bool {
    let normalized = trim(value).to_lowercase();
    if ["session", "always", "permanent", "forever", "persistent"]
        .iter()
        .any(|word| normalized.contains(word))
    {
        return false;
    }
    normalized == "once"
        || ["accept", "approve", "allow"].iter().any(|word| {
            normalized
                .strip_prefix(word)
                .is_some_and(|rest| matches!(rest, "" | "ed" | "once" | "-once" | "_once"))
        })
}

fn named_in_message(message: &str) -> Option<String> {
    let prefix = "allow chatgpt to use ";
    let head = message
        .get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))?;
    let body = message[head.len()..].strip_suffix('?')?;
    (!body.is_empty() && !body.contains(['\n', '\r', '\u{2028}', '\u{2029}']))
        .then(|| trim(body).to_owned())
}

/// `mcpAppApprovalForm`: only schema-backed approvals; any other form (credentials, free text, URLs) stays user input.
pub(super) fn app_approval(request: &Value) -> Option<AppApproval> {
    if !request.is_object() || request["mode"] != "form" {
        return None;
    }
    let meta = &request["_meta"];
    let message = bounded_label(&request["message"]);
    let named = [
        &meta["app_name"],
        &meta["appName"],
        &meta["app"],
        &meta["target"]["app"],
        &meta["target"]["name"],
        &meta["tool_params"]["app_name"],
        &meta["tool_params"]["app"],
        &meta["connector_name"],
        &meta["connectorName"],
    ]
    .into_iter()
    .find_map(bounded_label)
    .or_else(|| message.as_deref().and_then(named_in_message))
    .filter(|name| !name.is_empty())?;
    let schema = &request["requestedSchema"];
    let properties = schema.get("properties")?.as_object()?;
    let required = schema.get("required")?.as_array()?;
    if required.is_empty() || required.len() > 8 {
        return None;
    }
    let mut content = Map::new();
    for key in required {
        let key = key
            .as_str()
            .filter(|key| !key.is_empty() && utf16_len(key) <= 100)?;
        let field = properties.get(key).filter(|field| field.is_object())?;
        let from_one_of = field["oneOf"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|option| bounded_label(&option["const"]));
        let from_enum = field["enum"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned));
        let chosen = from_one_of
            .chain(from_enum)
            .find(|value| ordinary_approval(value))?;
        content.insert(key.to_owned(), json!(chosen));
    }
    let tool = bounded_label(&json!(named))
        .or_else(|| bounded_label(&request["serverName"]))
        .unwrap_or_else(|| "app_access".into());
    let (summary, summary_code) = match message {
        Some(message) => (message, None),
        None => (
            "App access requested".to_owned(),
            Some("chat.notice.appAccessRequested"),
        ),
    };
    Some(AppApproval {
        tool,
        summary,
        summary_code,
        allow: json!({"action": "accept", "content": content}),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn built(schema: Value) -> Option<Form> {
        form(&schema)
    }

    #[test]
    fn numbers_read_as_javascript_reads_them() {
        assert_eq!(js_number(" 12 "), 12.0);
        assert_eq!(js_number("0x10"), 16.0);
        assert_eq!(js_number("0b101"), 5.0);
        assert_eq!(js_number("1e3"), 1000.0);
        assert_eq!(js_number(""), 0.0);
        assert!(js_number("0x").is_nan());
        assert!(js_number("inf").is_nan());
        assert!(js_number("1_0").is_nan());
    }

    #[test]
    fn only_patterns_both_engines_read_alike_are_kept() {
        assert!(pattern("^[a-z]{3}-\\d+$").is_some());
        for refused in [
            "(ab)+",
            "a|b",
            "a.b",
            "[^a]",
            "a+b+",
            "\\s",
            "\\1",
            "é",
            "[",
            "a{2,}b{1,}",
            "[a-z&&b]",
            "[a--b]",
            "[a~~b]",
            "[[:alpha:]]",
            "\\<a\\>",
            "\\\\[[:alpha:]]",
            "\\\\+a+",
        ] {
            assert!(pattern(refused).is_none(), "{refused}");
        }
        assert!(pattern("a{2,}").is_some());
        assert!(pattern("\\+x+").is_some());
    }

    #[test]
    fn a_form_outside_what_a_card_can_collect_is_refused() {
        let text = json!({"type": "string"});
        assert!(built(json!({"properties": {"a": text}})).is_some());
        for schema in [
            json!({"properties": {}}),
            json!({"properties": {"password": text}}),
            json!({"properties": {"a": text}, "required": ["b"]}),
            json!({"properties": {"a": {"type": "object"}}}),
            json!({"properties": {"a": {"type": "string", "minLength": 1.5}}}),
            json!({"properties": {"a": {"type": "string", "enum": ["x", " x"]}}}),
            json!({"properties": {"a": {"type": "string", "format": "api-key"}}}),
        ] {
            assert!(built(schema.clone()).is_none(), "{schema}");
        }
    }

    #[test]
    fn answers_become_typed_content_inside_the_limits() {
        let form = built(json!({"properties": {
            "n": {"type": "integer", "minimum": 1, "maximum": 3},
            "b": {"type": "boolean"},
            "c": {"type": "string", "enum": [" red", "blue"]},
        }, "required": ["n", "b"]}))
        .expect("form");
        let ok =
            content(&form, Some("Q: n\nA: 2\n\nQ: b\nA: true\n\nQ: c\nA: red")).expect("content");
        assert_eq!(Value::Object(ok), json!({"n": 2, "b": true, "c": " red"}));
        for bad in [
            "Q: n\nA: 4\n\nQ: b\nA: true",
            "Q: n\nA: 1.5\n\nQ: b\nA: true",
            "Q: n\nA: 2",
            DISMISS,
            "",
        ] {
            assert!(content(&form, Some(bad)).is_none(), "{bad}");
        }
    }

    #[test]
    fn only_ordinary_once_choices_approve_app_access() {
        for ok in ["once", "Allow", " accept_once ", "accepted"] {
            assert!(ordinary_approval(ok), "{ok}");
        }
        for no in ["session", "always", "allow_forever", "deny", "approved"] {
            assert!(!ordinary_approval(no), "{no}");
        }
        let request = |names: Value| json!({"mode": "form", "message": "Allow ChatGPT to use Safari?", "requestedSchema": {"properties": {"approval": {"enum": names}}, "required": ["approval"]}});
        let found = app_approval(&request(json!(["session", "Once"]))).expect("approval");
        assert_eq!(found.tool, "Safari");
        assert_eq!(
            found.allow,
            json!({"action": "accept", "content": {"approval": "Once"}})
        );
        assert!(app_approval(&request(json!(["session", "always"]))).is_none());
    }
}
