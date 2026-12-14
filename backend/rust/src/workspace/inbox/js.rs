use serde_json::Value;

pub(super) fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

pub(super) fn number(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(f64::NAN),
        Some(Value::Null) => 0.0,
        Some(Value::Bool(flag)) => f64::from(u8::from(*flag)),
        _ => f64::NAN,
    }
}

pub(super) fn string(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        _ => String::new(),
    }
}

pub(super) fn whitespace(c: char) -> bool {
    matches!(
        c,
        '\t'..='\r'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

pub(super) fn trim(text: &str) -> &str {
    text.trim_matches(whitespace)
}

pub(super) fn utf16_lowercase(units: &[u16]) -> String {
    String::from_utf16_lossy(units).to_lowercase()
}

pub(super) fn clip(text: &str, max: usize) -> String {
    let value = trim(text);
    let units: Vec<u16> = value.encode_utf16().collect();
    if units.len() <= max {
        return value.to_owned();
    }
    let mut cut = max.saturating_sub(1);
    if cut > 0 && (0xd800..=0xdbff).contains(&units[cut - 1]) {
        cut -= 1;
    }
    let kept = String::from_utf16_lossy(&units[..cut]);
    format!("{}…", kept.trim_end_matches(whitespace))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn clip_counts_utf16_units_and_never_splits_a_pair() {
        assert_eq!(clip("\u{feff} hi \n", 10), "hi");
        assert_eq!(clip("\u{85}hi", 10), "\u{85}hi");
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("ab 🐭def", 4), "ab…");
        assert_eq!(clip("a🐭bc", 4), "a🐭…");
        assert_eq!(clip("🐭", 1), "…");
    }

    #[test]
    fn values_follow_javascript_truthiness_and_arithmetic() {
        for value in [json!(null), json!(false), json!(0), json!(""), json!(0.0)] {
            assert!(!truthy(Some(&value)), "{value}");
        }
        for value in [json!(true), json!(-1), json!("0"), json!([]), json!({})] {
            assert!(truthy(Some(&value)), "{value}");
        }
        assert!(!truthy(None));
        assert_eq!(number(Some(&json!(null))), 0.0);
        assert!(number(None).is_nan());
        assert!(number(Some(&json!("5"))).is_nan());
    }
}
