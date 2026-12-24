use super::text::{is_js_space, slice_utf16, trim, utf16_len};
use crate::template_privacy::redact_credentials;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

macro_rules! re {
    ($pattern:expr) => {{
        static PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).expect("pattern"));
        &*PATTERN
    }};
}

/// `redactSecretsInText`.
pub(super) fn redact_text(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    redact_credentials(text, &[])
}

fn mask(value: &str) -> String {
    if re!(r"^«redacted [0-9]+ chars»$").is_match(value) {
        value.to_owned()
    } else {
        format!("«redacted {} chars»", utf16_len(value))
    }
}

fn is_secret_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower == "omb_gate_upstream"
        || lower == "omb_remote_mcp_server"
        || lower.starts_with("omb_remote_mcp_config_")
        || ["pwd", "passphrase", "credential", "credentials", "cookie"].contains(&lower.as_str())
        || [
            "token",
            "secret",
            "password",
            "passwd",
            "apikey",
            "api_key",
            "authorization",
            "auth_token",
        ]
        .iter()
        .any(|part| lower.contains(part))
        || re!(r"(^|[_.-])keys?$").is_match(&lower)
}

/// `redactSecrets` of `server/redact.ts`.
fn redact_secrets(input: &Value, depth: usize) -> Value {
    match input {
        Value::String(text) => Value::String(redact_text(text)),
        Value::Array(items) if depth <= 12 => Value::Array(
            items
                .iter()
                .map(|item| {
                    if let Some(entry) = item.as_object()
                        && let (Some(name), Some(value)) = (
                            entry.get("name").and_then(Value::as_str),
                            entry.get("value").and_then(Value::as_str),
                        )
                    {
                        let mut entry = entry.clone();
                        let value = if is_secret_name(name) {
                            mask(value)
                        } else {
                            redact_text(value)
                        };
                        entry.insert("value".into(), Value::String(value));
                        return Value::Object(entry);
                    }
                    redact_secrets(item, depth + 1)
                })
                .collect(),
        ),
        Value::Object(map) if depth <= 12 => Value::Object(
            map.iter()
                .map(|(key, value)| match value {
                    Value::String(text) if is_secret_name(key) => {
                        (key.clone(), Value::String(mask(text)))
                    }
                    _ => (key.clone(), redact_secrets(value, depth + 1)),
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn secret_key(key: &str) -> bool {
    re!(r"(?i)token|secret|password|passwd|cookie|authorization|api.?key|(^|[_.-])keys?$")
        .is_match(key)
}

fn error_key(key: &str) -> bool {
    key.get(..5)
        .is_some_and(|head| head.eq_ignore_ascii_case("error"))
}

fn error_value(value: &Value) -> bool {
    value.is_string() || value.is_object() || value.is_array()
}

fn opens_json(text: &str) -> bool {
    text.trim_start_matches(is_js_space).starts_with(['[', '{'])
}

fn secret_keys_out(item: &Value, depth: usize) -> Value {
    match item {
        Value::Array(items) if depth <= 12 => Value::Array(
            items
                .iter()
                .map(|child| secret_keys_out(child, depth + 1))
                .collect(),
        ),
        Value::Object(map) if depth <= 12 => Value::Object(
            map.iter()
                .map(|(key, child)| {
                    let child = if secret_key(key) {
                        json!("[redacted]")
                    } else {
                        secret_keys_out(child, depth + 1)
                    };
                    (key.clone(), child)
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn error_text(value: &Value) -> String {
    let parsed = match value {
        Value::String(text) if opens_json(text) => {
            crate::json_input::from_str::<Value>(text).unwrap_or_else(|_| value.clone())
        }
        other => other.clone(),
    };
    let text = match &parsed {
        Value::String(text) => text.clone(),
        other => serde_json::to_string(&redact_secrets(&secret_keys_out(other, 0), 0))
            .unwrap_or_default(),
    };
    slice_utf16(trim(&redact_text(&text)), 500)
}

fn find_error(item: &Map<String, Value>, depth: usize) -> Option<&Value> {
    if depth > 12 {
        return None;
    }
    let entries: Vec<_> = item
        .iter()
        .take(40)
        .filter(|(key, _)| !secret_key(key))
        .collect();
    if let Some((_, child)) = entries
        .iter()
        .find(|(key, child)| error_key(key) && error_value(child))
    {
        return Some(child);
    }
    entries
        .iter()
        .filter_map(|(_, child)| child.as_object())
        .find_map(|child| find_error(child, depth + 1))
}

struct Budget {
    entries: i64,
    text: usize,
}

fn bounded(item: &Value, depth: usize, budget: &mut Budget) -> Value {
    budget.entries -= 1;
    if budget.entries < 0 || depth > 6 {
        if let Some(map) = item.as_object()
            && let Some(error) = find_error(map, 0)
        {
            return json!({"error": error_text(error), "…": "[additional data omitted]"});
        }
        return json!("[additional data omitted]");
    }
    match item {
        Value::String(text) => {
            if utf16_len(text) > budget.text {
                return json!("[large content omitted]");
            }
            if re!(r"(?i)^data:[^,\s]+;base64,").is_match(text) {
                return json!("[binary content omitted]");
            }
            if opens_json(text)
                && let Ok(parsed) = crate::json_input::from_str::<Value>(text)
            {
                return bounded(&parsed, depth + 1, budget);
            }
            budget.text = budget.text.saturating_sub(utf16_len(text));
            item.clone()
        }
        Value::Array(items) => {
            let mut out: Vec<Value> = items
                .iter()
                .take(40)
                .map(|child| bounded(child, depth + 1, budget))
                .collect();
            if items.len() > 40 {
                out.push(json!("[additional items omitted]"));
            }
            Value::Array(out)
        }
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, child) in map.iter().take(40) {
                let value = if secret_key(key) {
                    json!("[redacted]")
                } else if error_key(key) && error_value(child) {
                    Value::String(error_text(child))
                } else if matches!(key.to_lowercase().as_str(), "data" | "base64" | "blob")
                    && child.is_string()
                {
                    json!("[binary content omitted]")
                } else {
                    bounded(child, depth + 1, budget)
                };
                out.insert(key.clone(), value);
            }
            if map.len() > 40 {
                out.insert("…".into(), json!("[additional fields omitted]"));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// `toolDetailPreview`: undefined (`None`) stays unsaid.
pub(super) fn tool_detail_preview(value: Option<&Value>) -> Option<String> {
    let value = value?;
    let mut budget = Budget {
        entries: 200,
        text: 256_000,
    };
    let safe = redact_secrets(&bounded(value, 0, &mut budget), 0);
    let text = match &safe {
        Value::String(text) => text.clone(),
        other => serde_json::to_string_pretty(other).ok()?,
    };
    if trim(&text).is_empty() || text == "{}" || text == "[]" {
        return None;
    }
    Some(if utf16_len(&text) > 6_000 {
        format!("{}\n[… preview shortened]", slice_utf16(&text, 6_000))
    } else {
        text
    })
}

/// `commandSummary({command})`.
pub(super) fn command_summary(command: &str) -> String {
    let flat = re!(r"\s*[\r\n]+\s*").replace_all(command, " ");
    slice_utf16(trim(&redact_text(&flat)), 200)
}

/// `planChecklist(entries, "step")`.
pub(super) fn plan_checklist(entries: &Value) -> Option<String> {
    let lines: Vec<String> = entries
        .as_array()?
        .iter()
        .filter_map(|entry| {
            let words = entry["step"].as_str().map(collapse_space)?;
            if words.is_empty() {
                return None;
            }
            let mark = match entry["status"].as_str() {
                Some("completed") => "- [x]",
                Some("in_progress" | "inProgress") => "- [~]",
                _ => "- [ ]",
            };
            Some(format!("{mark} {words}"))
        })
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn collapse_space(text: &str) -> String {
    trim(
        &text
            .split(is_js_space)
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
    )
    .to_owned()
}
