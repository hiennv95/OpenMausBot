//! The spellings a saved value can take in text (pinned Node's `secretForms`), and masking them.
use super::{HELD_SECRET_MASK, js_len};

const MIN_SECRET: usize = 4;

/// `JSON.stringify(value).slice(1, -1)`.
fn json_inner(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out
}

fn html_escaped(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn percent(value: &str, keep: impl Fn(u8) -> bool, space_plus: bool) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if space_plus && byte == b' ' {
            out.push('+');
        } else if keep(byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `encodeURIComponent`.
fn uri_component(value: &str) -> String {
    percent(
        value,
        |b| b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b),
        false,
    )
}

/// `URLSearchParams` serialisation (application/x-www-form-urlencoded).
fn form_urlencoded(value: &str) -> String {
    percent(
        value,
        |b| b.is_ascii_alphanumeric() || b"*-._".contains(&b),
        true,
    )
}

/// Each distinct form of at least four UTF-16 units, in Node's insertion order.
pub fn secret_forms(value: &str) -> Vec<String> {
    let encoded = uri_component(value);
    let candidates = [
        value.to_owned(),
        json_inner(value),
        html_escaped(value),
        encoded.clone(),
        encoded.replace("%20", "+"),
        form_urlencoded(value),
    ];
    let mut forms: Vec<String> = Vec::new();
    for form in candidates {
        if !forms.contains(&form) {
            forms.push(form);
        }
    }
    forms.retain(|form| js_len(form) >= MIN_SECRET);
    forms
}

/// One pass over the original text, longest form first, so a shorter value never eats the front of a longer one.
pub fn mask(text: &str, forms: &[String]) -> String {
    let mut present: Vec<&str> = forms
        .iter()
        .map(String::as_str)
        .filter(|form| !form.is_empty() && text.contains(form))
        .collect();
    if present.is_empty() {
        return text.to_owned();
    }
    present.sort_by_key(|form| std::cmp::Reverse(js_len(form)));
    let pattern = present
        .iter()
        .map(|form| regex::escape(form))
        .collect::<Vec<_>>()
        .join("|");
    match regex::Regex::new(&pattern) {
        Ok(found) => found.replace_all(text, HELD_SECRET_MASK).into_owned(),
        Err(_) => present.iter().fold(text.to_owned(), |out, form| {
            out.replace(form, HELD_SECRET_MASK)
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forms_match_node() {
        assert_eq!(
            secret_forms("a b\"c&'!"),
            vec![
                "a b\"c&'!".to_owned(),
                "a b\\\"c&'!".to_owned(),
                "a b&quot;c&amp;&#39;!".to_owned(),
                "a%20b%22c%26'!".to_owned(),
                "a+b%22c%26'!".to_owned(),
                "a+b%22c%26%27%21".to_owned(),
            ]
        );
        assert!(secret_forms("abc").is_empty());
        assert_eq!(
            secret_forms("é1234"),
            vec!["é1234".to_owned(), "%C3%A91234".to_owned()]
        );
        assert_eq!(
            secret_forms("x\u{1}yz"),
            vec![
                "x\u{1}yz".to_owned(),
                "x\\u0001yz".to_owned(),
                "x%01yz".to_owned()
            ]
        );
    }

    #[test]
    fn masks_longest_first() {
        let forms = vec!["abcd".to_owned(), "abcdefgh".to_owned()];
        assert_eq!(
            mask("x abcdefgh y abcd", &forms),
            format!("x {m} y {m}", m = HELD_SECRET_MASK)
        );
        assert_eq!(mask("nothing here", &forms), "nothing here");
    }
}
