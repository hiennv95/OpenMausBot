//! What a fetched file's bytes and header become, and how a manifest's path is written into a request address.

/// A file's text as a browser's `TextDecoder` reads it: one leading byte order mark dropped, each invalid sequence a
/// replacement character.
pub fn text(bytes: &[u8]) -> String {
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(body).into_owned()
}

/// A string's length in UTF-16 code units, the unit the template folder's byte budget counts text in.
pub fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// A `content-length` value as a number; a value too long for one is the largest. `None` when it is not digits.
pub fn declared_length(value: &str) -> Option<u64> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(value.parse().unwrap_or(u64::MAX))
}

/// `path` with each `/`-separated part written as JavaScript's `encodeURIComponent` writes it.
pub fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(b"0123456789ABCDEF"[usize::from(byte >> 4)]));
            out.push(char::from(b"0123456789ABCDEF"[usize::from(byte & 15)]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_drops_one_byte_order_mark_and_replaces_invalid_bytes() {
        assert_eq!(text(b"\xEF\xBB\xBFname"), "name");
        assert_eq!(text(b"\xEF\xBB\xBF\xEF\xBB\xBFname"), "\u{feff}name");
        assert_eq!(text(b"a\xFFb"), "a\u{fffd}b");
        assert_eq!(text(b"a\xE2\x82"), "a\u{fffd}");
        assert_eq!(text(b""), "");
    }

    #[test]
    fn lengths_count_utf16_units() {
        assert_eq!(utf16_len("abc"), 3);
        assert_eq!(utf16_len("\u{1F600}"), 2);
        assert_eq!(utf16_len("é"), 1);
    }

    #[test]
    fn a_declared_length_is_digits_only() {
        assert_eq!(declared_length("0"), Some(0));
        assert_eq!(declared_length("1000001"), Some(1_000_001));
        assert_eq!(declared_length("99999999999999999999999"), Some(u64::MAX));
        for refused in ["", " 1", "1 ", "-1", "1e3", "0x10", "abc", "1,2"] {
            assert_eq!(declared_length(refused), None, "{refused:?}");
        }
    }

    #[test]
    fn paths_are_written_as_encode_uri_component_writes_them() {
        assert_eq!(
            encode_path("skills/triage/SKILL.md"),
            "skills/triage/SKILL.md"
        );
        assert_eq!(
            encode_path("skills/a/references/C# examples.md"),
            "skills/a/references/C%23%20examples.md"
        );
        assert_eq!(
            encode_path("skills/a/URL%20encoding.md"),
            "skills/a/URL%2520encoding.md"
        );
        assert_eq!(
            encode_path("skills/a/\u{4E2D}\u{6587}.md"),
            "skills/a/%E4%B8%AD%E6%96%87.md"
        );
        assert_eq!(encode_path("a b'(c)!~*.md"), "a%20b'(c)!~*.md");
        assert_eq!(
            encode_path("x&y=z+1,2;3@4$5:6?7[8]9{0}|"),
            "x%26y%3Dz%2B1%2C2%3B3%404%245%3A6%3F7%5B8%5D9%7B0%7D%7C"
        );
    }
}
