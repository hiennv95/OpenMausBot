pub(super) fn is_js_space(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

pub(super) fn trim(value: &str) -> &str {
    value.trim_matches(is_js_space)
}

pub(super) fn json_string(value: &str) -> String {
    serde_json::to_string(value).expect("a string always serializes")
}

pub(super) fn utf16_len(value: &str) -> usize {
    value.chars().map(char::len_utf16).sum()
}

/// The first `units` UTF-16 code units; a surrogate pair cut in half becomes U+FFFD, as Node encodes a lone surrogate.
pub(super) fn utf16_prefix(value: &str, units: usize) -> String {
    let mut out = String::new();
    let mut taken = 0;
    for ch in value.chars() {
        let width = ch.len_utf16();
        if taken + width > units {
            if taken < units {
                out.push('\u{FFFD}');
            }
            break;
        }
        out.push(ch);
        taken += width;
    }
    out
}

fn one_line(value: &str) -> String {
    let flat: String = value
        .chars()
        .map(|ch| {
            let code = u32::from(ch);
            if code < 0x20 || (0x7f..=0x9f).contains(&code) || code == 0x2028 || code == 0x2029 {
                ' '
            } else {
                ch
            }
        })
        .collect();
    let mut collapsed = String::with_capacity(flat.len());
    let mut in_space = false;
    for ch in flat.chars() {
        if is_js_space(ch) {
            if !in_space {
                collapsed.push(' ');
            }
            in_space = true;
        } else {
            collapsed.push(ch);
            in_space = false;
        }
    }
    trim(&collapsed).to_owned()
}

pub(super) fn clip(value: &str, max: usize) -> String {
    let flat = one_line(value);
    if utf16_len(&flat) > max {
        format!("{}…", utf16_prefix(&flat, max - 1))
    } else {
        flat
    }
}

pub(super) const ROSTER_NAME_MAX: usize = 80;

pub(crate) fn peer_name(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .filter(|ch| {
            !matches!(ch, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}')
        })
        .map(|ch| if ch == '[' || ch == ']' { ' ' } else { ch })
        .collect();
    clip(&cleaned, ROSTER_NAME_MAX)
}

/// A name in the live roster: brackets go, nothing else is removed (`liveRosterLabel`).
pub(crate) fn live_label(value: &str) -> String {
    clip(&value.replace(['[', ']'], " "), ROSTER_NAME_MAX)
}

pub(super) fn section_key(section: &str) -> &str {
    trim(section)
}
