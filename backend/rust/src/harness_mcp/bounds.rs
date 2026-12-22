//! Pinned Node's `outOfBounds` (`drivers/agents-schema.ts`): every call is held to the full schema's bounds before its
//! tool runs, and a call outside them is refused in words.

use regex::RegexBuilder;

use super::catalog::{catalog, tool_name};
use super::json::Json;

const PROBLEMS_SHOWN: usize = 4;

/// Why `arguments` fall outside the bounds of `tool`'s full schema; `None` when they fit.
pub(super) fn out_of_bounds(tool: &str, arguments: &Json) -> Option<String> {
    let schema = catalog()
        .agents
        .definitions
        .iter()
        .chain(&catalog().agents.mausbot)
        .find(|definition| tool_name(definition) == tool)?
        .get("inputSchema")?;
    let mut problems = Vec::new();
    check(schema, arguments, "", &mut problems);
    if problems.is_empty() {
        return None;
    }
    let shown = problems[..problems.len().min(PROBLEMS_SHOWN)].join("; ");
    let more = if problems.len() > PROBLEMS_SHOWN {
        format!("; and {} more", problems.len() - PROBLEMS_SHOWN)
    } else {
        String::new()
    };
    Some(format!(
        "{tool} was not run: {shown}{more}. Fix these and call it again."
    ))
}

fn number(node: &Json, key: &str) -> Option<f64> {
    match node.get(key) {
        Some(Json::Number(number)) => number.as_f64(),
        _ => None,
    }
}

fn check(node: &Json, value: &Json, whereat: &str, problems: &mut Vec<String>) {
    if !matches!(node, Json::Object(_)) || matches!(value, Json::Null) {
        return;
    }
    let at = if whereat.is_empty() {
        "arguments"
    } else {
        whereat
    };
    match value {
        Json::String(text) => {
            let length = text.chars().count() as f64;
            if let Some(min) = number(node, "minLength").filter(|min| length < *min) {
                problems.push(if length == 0.0 {
                    format!("{at} must not be empty")
                } else {
                    format!("{at} needs at least {min} characters (it has {length})")
                });
            }
            if let Some(max) = number(node, "maxLength").filter(|max| length > *max) {
                problems.push(format!(
                    "{at} takes at most {max} characters (it has {length})"
                ));
            }
            if let Some(pattern) = node.get("pattern").and_then(Json::as_str) {
                let matches = RegexBuilder::new(pattern)
                    .unicode(false)
                    .build()
                    .is_ok_and(|pattern| pattern.is_match(text));
                if !matches {
                    problems.push(format!("{at} must match {pattern}"));
                }
            }
        }
        Json::Number(count) => {
            let value = count.as_f64().unwrap_or(f64::NAN);
            if let Some(min) = number(node, "minimum").filter(|min| value < *min) {
                problems.push(format!("{at} must be at least {min} (it is {})", value));
            }
            if let Some(max) = number(node, "maximum").filter(|max| value > *max) {
                problems.push(format!("{at} must be at most {max} (it is {})", value));
            }
        }
        Json::Array(items) => {
            let length = items.len() as f64;
            if let Some(min) = number(node, "minItems").filter(|min| length < *min) {
                problems.push(if length == 0.0 {
                    format!("{at} must not be empty")
                } else {
                    format!("{at} needs at least {min} items (it has {length})")
                });
            }
            if let Some(max) = number(node, "maxItems").filter(|max| length > *max) {
                problems.push(format!("{at} takes at most {max} items (it has {length})"));
            }
            if node.get("uniqueItems") == Some(&Json::Bool(true)) {
                let mut seen: Vec<String> = Vec::new();
                let repeats = items.iter().any(|item| {
                    let text = serde_json::to_string(item).unwrap_or_default();
                    let repeated = seen.contains(&text);
                    seen.push(text);
                    repeated
                });
                if repeats {
                    problems.push(format!("{at} must not repeat an item"));
                }
            }
            if let Some(schema) = node.get("items") {
                for (index, item) in items.iter().enumerate() {
                    check(schema, item, &format!("{at}[{index}]"), problems);
                }
            }
        }
        Json::Object(entries) => {
            let declared = node.get("properties");
            for (key, child) in entries {
                let schema = declared
                    .and_then(|declared| declared.get(key))
                    .or_else(|| node.get("additionalProperties"));
                if let Some(schema) = schema {
                    let path = if whereat.is_empty() {
                        key.clone()
                    } else {
                        format!("{whereat}.{key}")
                    };
                    check(schema, child, &path, problems);
                }
            }
        }
        Json::Bool(_) | Json::Null => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Json {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn a_negative_offset_is_refused_in_words_and_other_calls_pass() {
        assert_eq!(
            out_of_bounds("tool_result_read", &args(r#"{"id":"x","offset":-1}"#)).as_deref(),
            Some(
                "tool_result_read was not run: offset must be at least 0 (it is -1). Fix these and call it again."
            )
        );
        assert_eq!(
            out_of_bounds("tool_result_read", &args(r#"{"id":"x","offset":1.5}"#)),
            None
        );
        assert_eq!(
            out_of_bounds("tool_result_read", &args(r#"{"id":"x","offset":null}"#)),
            None
        );
        assert_eq!(out_of_bounds("no_such_tool", &args("{}")), None);
    }
}
