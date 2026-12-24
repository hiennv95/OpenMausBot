/// ECMAScript `WhiteSpace` and `LineTerminator`, which `String.prototype.trim` uses.
pub(super) fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

pub(super) fn trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

pub(super) fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `text.slice(0, units)`: a split surrogate pair keeps its lone half as U+FFFD would, which `String` cannot hold.
pub(super) fn slice_utf16(text: &str, units: usize) -> String {
    let mut used = 0;
    let mut end = 0;
    for c in text.chars() {
        let width = c.len_utf16();
        if used + width > units {
            break;
        }
        used += width;
        end += c.len_utf8();
    }
    text[..end].to_owned()
}
