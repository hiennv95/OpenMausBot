//! The webhook settings a request may send, checked as pinned Node's zod 4 schemas check them: the first problem in the
//! schema's field order, worded as zod words it, and the fields kept in that order.

use serde_json::{Map, Value};

fn kind(value: Option<&Value>) -> &'static str {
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

fn expected(what: &str, value: Option<&Value>) -> String {
    format!("Invalid input: expected {what}, received {}", kind(value))
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

fn at(path: &str, message: String) -> String {
    format!("{path} {message}")
}

/// zod 4's `z.string().uuid()`: an RFC 9562 id, the nil id or the max id.
fn uuid(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 36 || [8, 13, 18, 23].iter().any(|&i| bytes[i] != b'-') {
        return false;
    }
    let hex = |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_hexdigit);
    if !(hex(0..8) && hex(9..13) && hex(14..18) && hex(19..23) && hex(24..36)) {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    lower == "00000000-0000-0000-0000-000000000000"
        || lower == "ffffffff-ffff-ffff-ffff-ffffffffffff"
        || ((b'1'..=b'8').contains(&bytes[14])
            && matches!(bytes[19], b'8' | b'9' | b'a' | b'b' | b'A' | b'B'))
}

fn string(name: &str, value: Option<&Value>) -> Result<(), String> {
    if value.is_some_and(Value::is_string) {
        Ok(())
    } else {
        Err(at(name, expected("string", value)))
    }
}

fn boolean(name: &str, value: &Value) -> Result<(), String> {
    if value.is_boolean() {
        Ok(())
    } else {
        Err(at(name, expected("boolean", Some(value))))
    }
}

fn one_of(name: &str, value: &Value, options: &[&str]) -> Result<(), String> {
    if options.iter().any(|option| value == option) {
        return Ok(());
    }
    let listed: Vec<String> = options
        .iter()
        .map(|option| format!("\"{option}\""))
        .collect();
    Err(at(
        name,
        format!("Invalid option: expected one of {}", listed.join("|")),
    ))
}

fn sized_string(name: &str, value: &Value, min: usize, max: Option<usize>) -> Result<(), String> {
    let Some(text) = value.as_str() else {
        return Err(at(name, expected("string", Some(value))));
    };
    if units(text) < min {
        return Err(at(
            name,
            format!("Too small: expected string to have >={min} characters"),
        ));
    }
    if let Some(max) = max.filter(|max| units(text) > *max) {
        return Err(at(
            name,
            format!("Too big: expected string to have <={max} characters"),
        ));
    }
    Ok(())
}

fn event_types(value: &Value) -> Result<(), String> {
    let Some(items) = value.as_array() else {
        return Err(at("eventTypes", expected("array", Some(value))));
    };
    for (index, item) in items.iter().enumerate() {
        if !item.is_string() {
            return Err(at(
                &format!("eventTypes.{index}"),
                expected("string", Some(item)),
            ));
        }
    }
    if items.len() > 20 {
        return Err(at(
            "eventTypes",
            "Too big: expected array to have <=20 items".to_owned(),
        ));
    }
    Ok(())
}

pub const PAYLOAD_FILTER_MAX_FIELDS: usize = 10;

fn payload_filter(value: &Value) -> Result<(), String> {
    let Some(filter) = value.as_object() else {
        return Err(at("payloadFilter", expected("record", Some(value))));
    };
    for (key, item) in filter {
        if units(key) > 200 {
            return Err(at(
                &format!("payloadFilter.{key}"),
                "Invalid key in record".to_owned(),
            ));
        }
        sized_string(&format!("payloadFilter.{key}"), item, 0, Some(200))?;
    }
    if filter.len() > PAYLOAD_FILTER_MAX_FIELDS {
        return Err(at(
            "payloadFilter",
            format!("A payload filter takes at most {PAYLOAD_FILTER_MAX_FIELDS} fields"),
        ));
    }
    Ok(())
}

fn pending_runs(value: &Value) -> Result<(), String> {
    let Some(number) = value.as_f64() else {
        return Err(at("maxPendingRuns", expected("number", Some(value))));
    };
    if number.fract() != 0.0 || number.abs() > 9_007_199_254_740_991.0 {
        return Err(at(
            "maxPendingRuns",
            "Invalid input: expected int, received number".to_owned(),
        ));
    }
    if number < 1.0 {
        return Err(at(
            "maxPendingRuns",
            "Too small: expected number to be >=1".to_owned(),
        ));
    }
    if number > 50.0 {
        return Err(at(
            "maxPendingRuns",
            "Too big: expected number to be <=50".to_owned(),
        ));
    }
    Ok(())
}

const FIELDS: [&str; 14] = [
    "automationId",
    "name",
    "prompt",
    "botId",
    "runOn",
    "delivery",
    "groupId",
    "enabled",
    "verificationPending",
    "eventTypes",
    "payloadFilter",
    "maxPendingRuns",
    "sameConversation",
    "preferredThreadId",
];

/// `triggerInputSchema.safeParse`, or with `patch` the partial schema with `preferredThreadId`.
pub fn parse(body: &Value, patch: bool) -> Result<Map<String, Value>, String> {
    let Some(input) = body.as_object() else {
        return Err(expected("object", Some(body)));
    };
    let mut out = Map::new();
    for name in FIELDS {
        if name == "preferredThreadId" && !patch {
            continue;
        }
        let value = input.get(name);
        let required = !patch && matches!(name, "name" | "prompt" | "botId");
        let Some(value) = value else {
            if required {
                string(name, None)?;
            }
            continue;
        };
        let nullable = matches!(
            name,
            "groupId" | "payloadFilter" | "maxPendingRuns" | "preferredThreadId"
        );
        if !(nullable && value.is_null()) {
            match name {
                "automationId" => match value.as_str() {
                    Some(text) if uuid(text) => {}
                    Some(_) => return Err(at(name, "Invalid UUID".to_owned())),
                    None => return Err(at(name, expected("string", Some(value)))),
                },
                "name" | "prompt" | "botId" => string(name, Some(value))?,
                "runOn" => one_of(name, value, &["maus", "cloud"])?,
                "delivery" => one_of(name, value, &["run", "post"])?,
                "groupId" => sized_string(name, value, 1, None)?,
                "enabled" | "verificationPending" | "sameConversation" => boolean(name, value)?,
                "eventTypes" => event_types(value)?,
                "payloadFilter" => payload_filter(value)?,
                "maxPendingRuns" => pending_runs(value)?,
                _ => sized_string(name, value, 1, Some(128))?,
            }
        }
        out.insert(name.to_owned(), value.clone());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn messages_follow_zod() {
        assert_eq!(
            parse(&json!(null), false).err().unwrap(),
            "Invalid input: expected object, received null"
        );
        assert_eq!(
            parse(&json!({}), false).err().unwrap(),
            "name Invalid input: expected string, received undefined"
        );
        assert_eq!(
            parse(
                &json!({"name":"a","prompt":"p","botId":"b","runOn":"x"}),
                false
            )
            .err()
            .unwrap(),
            "runOn Invalid option: expected one of \"maus\"|\"cloud\""
        );
        assert_eq!(
            parse(
                &json!({"name":"a","prompt":"p","botId":"b","maxPendingRuns":0.5}),
                false
            )
            .err()
            .unwrap(),
            "maxPendingRuns Invalid input: expected int, received number"
        );
        let kept = parse(
            &json!({"extra":1,"botId":"b","name":"a","prompt":"p","maxPendingRuns":null}),
            false,
        )
        .unwrap();
        assert_eq!(
            kept.keys().collect::<Vec<_>>(),
            ["name", "prompt", "botId", "maxPendingRuns"]
        );
        assert!(
            uuid("123e4567-e89b-12d3-a456-426614174000")
                && !uuid("123e4567-e89b-02d3-a456-426614174000")
        );
    }
}
