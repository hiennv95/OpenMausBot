//! Routines: what a schedule is, when it next runs, and a routine as `routines.json` keeps it.

pub mod input;
pub mod object;
pub mod schedule;
pub mod store;

use serde_json::Value;

/// JavaScript's `Number(value)`.
pub fn js_to_number(value: &Value) -> f64 {
    match value {
        Value::Null => 0.0,
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(text) => crate::js_data::number(text),
        Value::Array(_) => crate::js_data::number(&js_to_string(value)),
        Value::Object(_) => f64::NAN,
    }
}

/// JavaScript's `String(value)`.
pub fn js_to_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n
            .as_f64()
            .map_or_else(|| n.to_string(), crate::cloud_send::manifest::js_number),
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    js_to_string(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_owned(),
    }
}

/// A JSON number as `JSON.stringify` writes it: whole values without a fraction.
pub fn js_json_number(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        Value::from(value as i64)
    } else {
        serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
    }
}

/// `Number.isSafeInteger`.
pub fn safe_integer(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .filter(|n| n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0)
}
