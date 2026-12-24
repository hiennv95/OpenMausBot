use super::text::{is_js_space, utf16_len};
use serde_json::{Map, Value};

pub(super) type Fields = Map<String, Value>;

/// `String(value)` for the values a Codex message can hold in a text field.
pub(super) fn js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".into(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    js_string(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// JavaScript truthiness of a parsed value.
pub(super) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

pub(super) fn non_empty_str(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

pub(super) fn count(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| {
        value
            .as_f64()
            .filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n <= 9_007_199_254_740_991.0)
            .map(|n| n as u64)
    })
}

/// A JavaScript number as JSON writes it: whole values have no fraction.
pub(super) fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        Value::from(value as i64)
    } else {
        serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
    }
}

/// `value ?? 0` read as a number.
pub(super) fn number_or_zero(value: &Value) -> f64 {
    value.as_f64().unwrap_or(0.0)
}

pub(super) fn last_utf16(text: &str, units: usize) -> String {
    let total = utf16_len(text);
    if total <= units {
        return text.to_owned();
    }
    let skip = total - units;
    let mut seen = 0;
    let mut start = text.len();
    for (at, c) in text.char_indices() {
        if seen >= skip {
            start = at;
            break;
        }
        seen += c.len_utf16();
    }
    text[start..].to_owned()
}

pub(super) fn is_blank(text: &str) -> bool {
    text.chars().all(is_js_space)
}
