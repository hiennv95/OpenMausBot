use super::unsupported;
use serde_json::Value;
use std::io;

/// ECMAScript `String.prototype.trim`, whose whitespace set differs from Rust's: it includes U+FEFF and excludes U+0085.
pub(in crate::workspace) fn js_trim(text: &str) -> &str {
    text.trim_matches(|character: char| {
        matches!(
            character,
            '\t' | '\n' | '\u{B}' | '\u{C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
                ..='\u{200A}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202F}'
                    | '\u{205F}'
                    | '\u{3000}'
                    | '\u{FEFF}'
        )
    })
}

pub(super) fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

pub(super) fn js_slice(text: &str, units: usize) -> io::Result<String> {
    let mut taken = 0;
    let mut out = String::new();
    for character in text.chars() {
        let width = character.len_utf16();
        if taken + width > units {
            if taken < units {
                return Err(unsupported("text Node would cut inside a surrogate pair"));
            }
            break;
        }
        taken += width;
        out.push(character);
    }
    Ok(out)
}

pub(in crate::workspace) fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|number| number != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}
