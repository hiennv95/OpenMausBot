use super::Failure;
use regex::Regex;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

fn drive(href: &str) -> bool {
    let bytes = href.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

fn scheme(href: &str) -> bool {
    let mut chars = href.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && href.split_once(':').is_some_and(|(name, _)| {
            name.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
        })
}

fn decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let pair = value.get(at + 1..at + 3)?;
            out.push(
                u8::from_str_radix(pair, 16)
                    .ok()
                    .filter(|_| pair.bytes().all(|b| b.is_ascii_hexdigit()))?,
            );
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Split before decoding and decode once, so authorization and opening see the same path.
fn decoded_suffix_removed(href: &str) -> Result<String, Failure> {
    let path = href.split(['?', '#']).next().unwrap_or_default();
    if path.is_empty() {
        return Err(Failure::new(400, "path must be a non-empty file link"));
    }
    decode(path).ok_or_else(|| Failure::new(400, "path must be a valid file link"))
}

/// Pinned Node's `referencedPath` (server/message-file.ts) for a POSIX host.
pub(super) fn path(href: &str, portable: bool, allow_unc: bool) -> Result<String, Failure> {
    if href.is_empty() || href.len() > 8_192 || href.contains('\0') {
        return Err(Failure::new(400, "path must be a non-empty file link"));
    }
    if drive(href) || href.starts_with("\\\\") {
        return decoded_suffix_removed(href);
    }
    if href.starts_with("//") {
        if !allow_unc {
            return Err(Failure::new(
                400,
                "protocol-relative web links are not local files",
            ));
        }
        return decoded_suffix_removed(href);
    }
    if scheme(href) {
        let invalid = || Failure::new(400, "path must be a valid file link");
        let url = url::Url::parse(href).map_err(|_| invalid())?;
        if url.scheme() != "file"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(Failure::new(
                400,
                "only local file links can be downloaded here",
            ));
        }
        if let Some(host) = url
            .host_str()
            .filter(|host| !host.is_empty() && *host != "localhost")
        {
            return Ok(format!(
                "//{host}{}",
                decode(url.path()).ok_or_else(invalid)?
            ));
        }
        if !portable {
            if url.path().to_ascii_lowercase().contains("%2f") {
                return Err(invalid());
            }
            return decode(url.path()).ok_or_else(invalid);
        }
        let decoded = decode(url.path()).ok_or_else(invalid)?;
        return Ok(
            if decoded.len() >= 4 && drive(&decoded[1..]) && decoded.starts_with('/') {
                decoded[1..].to_owned()
            } else {
                decoded
            },
        );
    }
    decoded_suffix_removed(href)
}

fn lexical(path: &str, absolute: bool) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            ".." if absolute => {}
            other => parts.push(other),
        }
    }
    parts.join("/")
}

/// Lexical identity of a link: two spellings of one place compare equal, nothing on disk is consulted.
fn identity(href: &str) -> Option<String> {
    let path = path(href, true, true).ok()?;
    if drive(&path) || path.starts_with("\\\\") || path.starts_with("//") {
        return Some(format!("windows:{}", path.replace('/', "\\")));
    }
    if path.starts_with('/') {
        return Some(format!("posix:/{}", lexical(&path, true)));
    }
    let trailing = path.ends_with('/') && !path.is_empty();
    let normal = lexical(&path, false);
    let normal = if normal.is_empty() {
        ".".to_owned()
    } else {
        normal
    };
    Some(format!(
        "relative:{normal}{}",
        if trailing { "/" } else { "" }
    ))
}

pub(super) fn resolve(base: &Path, requested: &Path) -> PathBuf {
    let joined = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        base.join(requested)
    };
    let mut out = PathBuf::from("/");
    for component in joined.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
            _ => {}
        }
    }
    out
}

fn decode_attribute(value: &str) -> String {
    static ENTITY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"&(quot|lt|gt|amp);|&#(9|10|13);").expect("entity pattern"));
    ENTITY
        .replace_all(value, |caps: &regex::Captures| {
            match (
                caps.get(1).map(|m| m.as_str()),
                caps.get(2).map(|m| m.as_str()),
            ) {
                (_, Some("9")) => "\t",
                (_, Some("10")) => "\n",
                (_, Some("13")) => "\r",
                (Some("quot"), _) => "\"",
                (Some("lt"), _) => "<",
                (Some("gt"), _) => ">",
                _ => "&",
            }
            .to_owned()
        })
        .into_owned()
}

fn html_block_start(line: &str) -> Option<bool> {
    let rest = line.trim_start_matches(' ');
    if line.len() - rest.len() > 3 || !rest.starts_with('<') {
        return None;
    }
    let lower = rest.to_ascii_lowercase();
    let raw = [
        "<!--",
        "<?",
        "<![",
        "<script",
        "<pre",
        "<style",
        "<textarea",
    ]
    .iter()
    .any(|start| lower.starts_with(start))
        || lower
            .strip_prefix("<!")
            .is_some_and(|tail| tail.starts_with(|c: char| c.is_ascii_alphabetic()));
    let tag = lower.starts_with('<')
        && lower[1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '/');
    (raw || tag).then_some(raw)
}

/// A link or image on this line that a later line may close or continue: no `)` after a `](`, a title, or a `[` never closed.
fn link_open(line: &str) -> bool {
    line.matches('[').count() > line.matches(']').count()
        || line.match_indices("](").any(|(at, _)| {
            line[at + 2..]
                .split_once(')')
                .is_none_or(|(dest, _)| dest.contains(['"', '\'', '(', '<', '`']))
        })
}

/// The display name of an exact standalone `<attached-…/>` line of a message that grants `requested`.
/// Without Node's Markdown parser this grants only what that parser would also grant and may refuse more:
/// a tag inside a fence, an indented block, a quote, a list or any HTML block is never granted, nor one that code, HTML or
/// a link begun earlier in its paragraph may hold.
pub(super) fn attachment_name(text: &str, requested: &str) -> Option<String> {
    static TAG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^<attached-(?:image|file)[\t ]+path="([^"\r\n]*)"(?:[\t ]+name="([^"\r\n]*)")?[\t ]*/>$"#)
            .expect("tag pattern")
    });
    let wanted = identity(requested)?;
    let lines: Vec<&str> = text
        .split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .collect();
    let mut fence: Option<(char, usize)> = None;
    let mut previous_text = false;
    let mut in_html = false;
    let mut open_inline = false;
    for (index, line) in lines.iter().enumerate() {
        let rest = line.trim_start_matches(' ');
        let indent = line.len() - rest.len();
        if let Some((marker, size)) = fence {
            if indent <= 3
                && rest.trim_end().chars().all(|c| c == marker)
                && rest.trim_end().len() >= size
            {
                fence = None;
            }
            continue;
        }
        if indent <= 3
            && let Some(marker) = rest.chars().next().filter(|c| matches!(c, '`' | '~'))
        {
            let size = rest.chars().take_while(|c| *c == marker).count();
            if size >= 3 && !(marker == '`' && rest[size..].contains('`')) {
                fence = Some((marker, size));
                previous_text = false;
                continue;
            }
        }
        if line.trim().is_empty() {
            previous_text = false;
            in_html = false;
            open_inline = false;
            continue;
        }
        let tag = (indent <= 3 && !line.starts_with('\t'))
            .then(|| TAG.captures(rest.trim_end()))
            .flatten();
        if let Some(caps) = tag {
            let starts_block = !previous_text && !in_html;
            let ends_block = lines
                .get(index + 1)
                .is_none_or(|next| next.trim().is_empty());
            if starts_block && !ends_block {
                in_html = true;
            }
            if !in_html
                && !open_inline
                && decode_attribute(&caps[1]).as_str() != ""
                && identity(&decode_attribute(&caps[1])).as_deref() == Some(wanted.as_str())
            {
                let shown = caps.get(2).map_or(&caps[1], |name| name.as_str());
                return Some(super::names::safe_display_name(&decode_attribute(shown)));
            }
            previous_text = true;
            continue;
        }
        if in_html {
            continue;
        }
        open_inline |= line.contains(['`', '<']) || link_open(line);
        match html_block_start(line) {
            Some(true) => return None,
            Some(false) if !previous_text => in_html = true,
            _ => {}
        }
        previous_text = true;
    }
    None
}

/// False when the text cannot name the file at all, so that no link in it can reach it.
pub(super) fn can_link(text: &str, requested: &str) -> bool {
    let Ok(path) = path(requested, true, true) else {
        return false;
    };
    let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
    if name.is_empty() {
        return false;
    }
    let encoded: String = name
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect();
    text.contains(name)
        || text.contains(&encoded)
        || text
            .to_ascii_lowercase()
            .contains(&encoded.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAG: &str = r#"<attached-file path="a/b.txt" name="b.txt" />"#;

    #[test]
    fn only_a_standalone_tag_grants_its_path() {
        let grants = |text: &str, path: &str| attachment_name(text, path);
        assert_eq!(
            grants(&format!("hi\n{TAG}"), "./a/x/../b.txt").as_deref(),
            Some("b.txt")
        );
        assert_eq!(grants(&format!("hi {TAG}"), "a/b.txt"), None);
        assert_eq!(
            grants(&format!("![p](a/b.txt) [l](c)\n{TAG}"), "a/b.txt").as_deref(),
            Some("b.txt")
        );
        assert_eq!(grants(&format!("[a\n{TAG}\n](b)"), "a/b.txt"), None);
        assert_eq!(grants(&format!("```\n{TAG}\n```"), "a/b.txt"), None);
        assert_eq!(grants(&format!("> {TAG}"), "a/b.txt"), None);
        assert_eq!(grants(&format!("    {TAG}"), "a/b.txt"), None);
        assert_eq!(grants(&format!("{TAG}\ntext"), "a/b.txt"), None);
        assert_eq!(grants(&format!("<div>\n{TAG}"), "a/b.txt"), None);
        assert_eq!(grants(&format!("<!--\n\n{TAG}"), "a/b.txt"), None);
        assert_eq!(
            grants(&format!("{TAG}\n\ntext"), "a/b.txt").as_deref(),
            Some("b.txt")
        );
        assert_eq!(grants(&format!("hi\n{TAG}"), "a/c.txt"), None);
        assert_eq!(grants(&format!("a `b\n{TAG}\nc` d"), "a/b.txt"), None);
        assert_eq!(grants(&format!("a <i x='\n{TAG}\n'>"), "a/b.txt"), None);
        assert_eq!(grants(&format!("[a](b '\n{TAG}\n')"), "a/b.txt"), None);
        assert_eq!(
            grants(&format!("a `b`\n\n{TAG}"), "a/b.txt").as_deref(),
            Some("b.txt")
        );
    }

    #[test]
    fn links_decode_once_and_only_local_schemes_pass() {
        assert_eq!(path("a%20b?x#y", false, true).ok().as_deref(), Some("a b"));
        assert_eq!(
            path("a%2", false, true).err().map(|e| e.message),
            Some("path must be a valid file link".to_owned())
        );
        assert_eq!(
            path("file:///etc/hosts", false, true).ok().as_deref(),
            Some("/etc/hosts")
        );
        assert!(path("http://example.test/a", false, true).is_err());
        assert!(path("//host/a", false, false).is_err());
        assert!(path("", false, true).is_err());
    }
}
