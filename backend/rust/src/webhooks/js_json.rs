//! `JSON.stringify` of a parsed value, numbers written as JavaScript writes them.

use serde_json::Value;

fn number(value: &serde_json::Number) -> String {
    value
        .as_f64()
        .map_or_else(|| value.to_string(), crate::cloud_send::manifest::js_number)
}

fn write(value: &Value, indent: Option<&str>, depth: usize, out: &mut String) {
    match value {
        Value::Number(n) => out.push_str(&number(n)),
        Value::Array(items) if !items.is_empty() => {
            out.push('[');
            for (at, item) in items.iter().enumerate() {
                if at > 0 {
                    out.push(',');
                }
                newline(indent, depth + 1, out);
                write(item, indent, depth + 1, out);
            }
            newline(indent, depth, out);
            out.push(']');
        }
        Value::Object(map) if !map.is_empty() => {
            out.push('{');
            for (at, (key, item)) in map.iter().enumerate() {
                if at > 0 {
                    out.push(',');
                }
                newline(indent, depth + 1, out);
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                if indent.is_some() {
                    out.push(' ');
                }
                write(item, indent, depth + 1, out);
            }
            newline(indent, depth, out);
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
}

fn newline(indent: Option<&str>, depth: usize, out: &mut String) {
    if let Some(indent) = indent {
        out.push('\n');
        for _ in 0..depth {
            out.push_str(indent);
        }
    }
}

pub fn stringify(value: &Value) -> String {
    let mut out = String::new();
    write(value, None, 0, &mut out);
    out
}

pub fn pretty(value: &Value) -> String {
    let mut out = String::new();
    write(value, Some("  "), 0, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_and_layout_follow_javascript() {
        assert_eq!(
            pretty(&json!({"a": [1.0, 1e21], "b": {}, "c": []})),
            "{\n  \"a\": [\n    1,\n    1e+21\n  ],\n  \"b\": {},\n  \"c\": []\n}"
        );
        assert_eq!(stringify(&json!({"a": 2.5})), "{\"a\":2.5}");
    }
}
