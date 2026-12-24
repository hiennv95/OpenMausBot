//! The Data routes' request bodies, refused in the words pinned Node's zod 4.6.7 schemas use.

use serde_json::Value;

use super::{js_len, limits};

pub(super) enum Shape {
    Text { min: usize, max: usize },
    CardId,
    Whole { min: f64, max: Option<f64> },
    Flag,
    OneOf(&'static [&'static str]),
    Record,
    Object(&'static [Field]),
}

pub(super) struct Field {
    name: &'static str,
    shape: Shape,
    required: bool,
}

const fn must(name: &'static str, shape: Shape) -> Field {
    Field {
        name,
        shape,
        required: true,
    }
}

const fn may(name: &'static str, shape: Shape) -> Field {
    Field {
        name,
        shape,
        required: false,
    }
}

const fn up_to(max: usize) -> Shape {
    Shape::Text { min: 0, max }
}

const IDENTIFIER: Shape = Shape::Text { min: 1, max: 300 };

pub(super) const PAGE: Shape = Shape::Object(&[
    may("table", IDENTIFIER),
    may("cardId", Shape::CardId),
    must(
        "offset",
        Shape::Whole {
            min: 0.0,
            max: None,
        },
    ),
    must(
        "limit",
        Shape::Whole {
            min: 1.0,
            max: Some(limits::PAGE_SIZE as f64),
        },
    ),
    may(
        "sort",
        Shape::Object(&[
            must("column", up_to(300)),
            must("direction", Shape::OneOf(&["asc", "desc"])),
        ]),
    ),
    may("filter", up_to(200)),
    may("filterColumn", IDENTIFIER),
]);

const CHART: Shape = Shape::Object(&[
    must(
        "type",
        Shape::OneOf(&[
            "bar",
            "line",
            "area",
            "scatter",
            "histogram",
            "pie",
            "heatmap",
        ]),
    ),
    must("x", up_to(200)),
    may("y", up_to(200)),
    may("color", up_to(200)),
    may(
        "agg",
        Shape::OneOf(&["count", "sum", "avg", "min", "max", "median"]),
    ),
    may("sort", Shape::OneOf(&["x", "-x", "y", "-y"])),
    may(
        "limit",
        Shape::Whole {
            min: 1.0,
            max: Some(1000.0),
        },
    ),
    may("stack", Shape::Flag),
    may(
        "timeUnit",
        Shape::OneOf(&["hour", "day", "week", "month", "quarter", "year"]),
    ),
    may(
        "bins",
        Shape::Whole {
            min: 2.0,
            max: Some(500.0),
        },
    ),
    may("size", up_to(200)),
]);

pub(super) const RUN: Shape = Shape::Object(&[
    must("sql", up_to(100_000)),
    may("cardId", Shape::CardId),
    may("title", up_to(200)),
    may("chart", CHART),
    may("vegaLite", Shape::Record),
    may("live", Shape::Flag),
]);

pub(super) const CANCEL: Shape = Shape::Object(&[must("cardId", Shape::CardId)]);

pub(super) const PATCH: Shape = Shape::Object(&[
    may("title", Shape::Text { min: 1, max: 200 }),
    may("pinned", Shape::Flag),
]);

pub(super) const EXPORT: Shape = Shape::Object(&[
    may("cardId", Shape::CardId),
    may("table", IDENTIFIER),
    must(
        "format",
        Shape::OneOf(&["csv", "parquet", "xlsx", "png", "svg"]),
    ),
]);

const SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

pub(super) fn is_card_id(text: &str) -> bool {
    text.strip_prefix("c_")
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

fn received(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

fn quoted(names: &[&str], between: &str) -> String {
    let names: Vec<String> = names.iter().map(|name| format!("\"{name}\"")).collect();
    names.join(between)
}

/// Every issue as `path: message`, joined by `; `; `None` when the body fits.
pub(super) fn problem(shape: &Shape, body: &Value) -> Option<String> {
    let mut issues = Vec::new();
    check(shape, Some(body), "", &mut issues);
    (!issues.is_empty()).then(|| issues.join("; "))
}

fn check(shape: &Shape, value: Option<&Value>, path: &str, issues: &mut Vec<String>) {
    let shown = if path.is_empty() { "body" } else { path };
    let mut issue = |message: String| issues.push(format!("{shown}: {message}"));
    let wrong = |expected: &str| {
        format!(
            "Invalid input: expected {expected}, received {}",
            received(value)
        )
    };
    match shape {
        Shape::Text { min, max } => match value {
            Some(Value::String(text)) => {
                if js_len(text) < *min {
                    issue(format!(
                        "Too small: expected string to have >={min} characters"
                    ));
                }
                if js_len(text) > *max {
                    issue(format!(
                        "Too big: expected string to have <={max} characters"
                    ));
                }
            }
            _ => issue(wrong("string")),
        },
        Shape::CardId => match value {
            Some(Value::String(text)) if is_card_id(text) => {}
            Some(Value::String(_)) => {
                issue("Invalid string: must match pattern /^c_\\d+$/".to_owned());
            }
            _ => issue(wrong("string")),
        },
        Shape::Whole { min, max } => match value.and_then(Value::as_f64) {
            None => issue(wrong("number")),
            Some(number) if number.fract() != 0.0 => issue(wrong("int")),
            Some(number) => {
                if number > SAFE_INTEGER {
                    issue(format!("Too big: expected int to be <={SAFE_INTEGER}"));
                }
                if number < -SAFE_INTEGER {
                    issue(format!("Too small: expected int to be >=-{SAFE_INTEGER}"));
                }
                if number < *min {
                    issue(format!("Too small: expected number to be >={min}"));
                }
                if let Some(max) = max.filter(|max| number > *max) {
                    issue(format!("Too big: expected number to be <={max}"));
                }
            }
        },
        Shape::Flag => {
            if !matches!(value, Some(Value::Bool(_))) {
                issue(wrong("boolean"));
            }
        }
        Shape::OneOf(options) => {
            if !value
                .and_then(Value::as_str)
                .is_some_and(|text| options.contains(&text))
            {
                issue(format!(
                    "Invalid option: expected one of {}",
                    quoted(options, "|")
                ));
            }
        }
        Shape::Record => {
            if !matches!(value, Some(Value::Object(_))) {
                issue(wrong("record"));
            }
        }
        Shape::Object(fields) => {
            let Some(Value::Object(object)) = value else {
                issue(wrong("object"));
                return;
            };
            for field in *fields {
                let value = object.get(field.name);
                if value.is_some() || field.required {
                    let path = match path {
                        "" => field.name.to_owned(),
                        path => format!("{path}.{}", field.name),
                    };
                    check(&field.shape, value, &path, issues);
                }
            }
            let unknown: Vec<&str> = object
                .keys()
                .map(String::as_str)
                .filter(|key| fields.iter().all(|field| field.name != *key))
                .collect();
            if !unknown.is_empty() {
                let keys = if unknown.len() == 1 { "key" } else { "keys" };
                issues.push(format!(
                    "{shown}: Unrecognized {keys}: {}",
                    quoted(&unknown, ", ")
                ));
            }
        }
    }
}
