//! `windowsPathDestinations` of pinned Node (shared/markdown-windows-paths.ts): in a link, image or definition
//! destination whose decoded text so far starts with a drive (`C:`, `C:\`, `C:/`), a backslash before punctuation other
//! than `\`, `(`, `)`, `<` and `>` stays in the path. markdown-rs gives only the decoded destination, so the raw one is
//! found again in the source and accepted only when its ordinary decoding equals markdown-rs's.

use markdown::mdast::Node;

const STILL_ESCAPES: [char; 5] = ['\\', '(', ')', '<', '>'];

/// The destination of a link, image or definition as Node reads it, or `None` when it cannot be told for certain.
pub(super) fn destination(source: &str, node: &Node) -> Option<String> {
    let (url, children) = match node {
        Node::Link(link) => (&link.url, Some(&link.children)),
        Node::Image(image) => (&image.url, None),
        Node::Definition(definition) => (&definition.url, None),
        _ => return None,
    };
    if !starts_with_drive_letter(url) {
        return Some(url.clone());
    }
    let position = node.position()?;
    let raw = source.get(position.start.offset..position.end.offset)?;
    let starts: Vec<usize> = match node {
        Node::Definition(_) => definition_destination_start(raw).into_iter().collect(),
        Node::Link(_) => {
            let label_end = match children.and_then(|all| all.last()) {
                Some(last) => last
                    .position()?
                    .end
                    .offset
                    .checked_sub(position.start.offset)?,
                None => 1,
            };
            raw.get(label_end..)
                .filter(|rest| rest.starts_with("]("))
                .map(|_| vec![label_end + 2])
                .unwrap_or_default()
        }
        _ => raw
            .match_indices("](")
            .filter(|(at, _)| *at >= 2)
            .map(|(at, _)| at + 2)
            .collect(),
    };
    let mut found: Option<String> = None;
    for start in starts {
        let Some(region) = destination_region(raw, start) else {
            continue;
        };
        if decode(region, false).as_deref() != Some(url.as_str()) {
            continue;
        }
        let kept = decode(region, true)?;
        match &found {
            Some(earlier) if *earlier != kept => return None,
            _ => found = Some(kept),
        }
    }
    found
}

fn starts_with_drive_letter(url: &str) -> bool {
    let bytes = url.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// `^[A-Za-z]:(?:[\\/]|$)`.
fn drive(text: &str) -> bool {
    starts_with_drive_letter(text) && matches!(text.as_bytes().get(2), None | Some(b'\\' | b'/'))
}

fn definition_destination_start(raw: &str) -> Option<usize> {
    let bytes = raw.as_bytes();
    if bytes.first() != Some(&b'[') {
        return None;
    }
    let mut at = 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'[' => return None,
            b']' => break,
            _ => at += 1,
        }
    }
    (bytes.get(at + 1) == Some(&b':')).then_some(at + 2)
}

/// The raw destination that starts after optional white space at `start`: inside `<…>`, or up to white space, a
/// control character or the `)` that closes the resource.
fn destination_region(raw: &str, start: usize) -> Option<&str> {
    let bytes = raw.as_bytes();
    let mut at = start;
    let mut line_endings = 0;
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b' ' | b'\t' => at += 1,
            b'\n' | b'\r' if line_endings == 0 => {
                line_endings += 1;
                at += if bytes[at..].starts_with(b"\r\n") {
                    2
                } else {
                    1
                };
            }
            _ => break,
        }
    }
    if bytes.get(at) == Some(&b'<') {
        let open = at + 1;
        let mut end = open;
        while let Some(&byte) = bytes.get(end) {
            match byte {
                b'\\' if bytes.get(end + 1).is_some_and(u8::is_ascii_punctuation) => end += 2,
                b'>' => return raw.get(open..end),
                b'<' | b'\n' | b'\r' => return None,
                _ => end += 1,
            }
        }
        return None;
    }
    let mut end = at;
    let mut depth = 0usize;
    while let Some(&byte) = bytes.get(end) {
        match byte {
            b'\\' if bytes.get(end + 1).is_some_and(u8::is_ascii_punctuation) => end += 2,
            b'(' => {
                depth += 1;
                end += 1;
            }
            b')' if depth == 0 => break,
            b')' => {
                depth -= 1;
                end += 1;
            }
            0..=0x20 | 0x7f => break,
            _ => end += 1,
        }
    }
    (end > at).then(|| raw.get(at..end)).flatten()
}

/// CommonMark's decoding of a destination (escapes and character references); with `windows`, Node's extension keeps
/// the backslash of an escape once the decoded text so far starts with a drive.
fn decode(region: &str, windows: bool) -> Option<String> {
    let mut out = String::with_capacity(region.len());
    let mut rest = region;
    while let Some(c) = rest.chars().next() {
        if c == '\\'
            && let Some(next) = rest[1..].chars().next().filter(char::is_ascii_punctuation)
        {
            if windows && drive(&out) && !STILL_ESCAPES.contains(&next) {
                out.push('\\');
            }
            out.push(next);
            rest = &rest[2..];
            continue;
        }
        if c == '&'
            && let Some((value, used)) = reference(rest)
        {
            out.push_str(&value);
            rest = &rest[used..];
            continue;
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    Some(out)
}

/// A character reference at the start of `text` and its length, as micromark reads one.
fn reference(text: &str) -> Option<(String, usize)> {
    let end = text.find(';')?;
    let body = &text[1..end];
    if let Some(number) = body.strip_prefix('#') {
        let (digits, radix, most) = match number.strip_prefix(['x', 'X']) {
            Some(hex) => (hex, 16, 6),
            None => (number, 10, 7),
        };
        let valid =
            !digits.is_empty() && digits.len() <= most && digits.chars().all(|c| c.is_digit(radix));
        return valid.then(|| (markdown::decode_numeric(digits, radix), end + 1));
    }
    let valid =
        !body.is_empty() && body.len() <= 31 && body.chars().all(|c| c.is_ascii_alphanumeric());
    if !valid {
        return None;
    }
    markdown::decode_named(body, true).map(|value| (value, end + 1))
}
