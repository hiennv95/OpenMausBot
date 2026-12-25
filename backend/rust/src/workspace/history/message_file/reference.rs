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
pub(super) fn identity(href: &str, allow_unc: bool) -> Option<String> {
    let path = path(href, true, allow_unc).ok()?;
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

/// `messageAttachmentName`: the display name of the first standalone `<attached-…/>` tag whose path is `requested`.
pub(super) fn attachment_name(text: &str, requested: &str) -> Option<String> {
    static TAG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^<attached-(?:image|file)[\t ]+path="([^"\r\n]*)"(?:[\t ]+name="([^"\r\n]*)")?[\t ]*/>$"#)
            .expect("tag pattern")
    });
    let wanted = identity(requested, true)?;
    omb_backend::markdown_links::standalone_html(text)?
        .iter()
        .find_map(|value| {
            let caps = TAG.captures(value)?;
            let path = decode_attribute(&caps[1]);
            (identity(&path, true).as_deref() == Some(wanted.as_str())).then(|| {
                let shown = caps
                    .get(2)
                    .map_or_else(|| path.clone(), |name| decode_attribute(name.as_str()));
                super::names::safe_display_name(&shown)
            })
        })
}

/// `messageReferencesFile`: a link, image, used definition or plain path of the text names `requested`.
pub(super) fn references_file(text: &str, requested: &str) -> bool {
    let Some(wanted) = identity(requested, true) else {
        return false;
    };
    omb_backend::markdown_links::rendered_targets(text, true).is_some_and(|targets| {
        targets
            .iter()
            .any(|target| identity(target, false).as_deref() == Some(wanted.as_str()))
    })
}

/// `referencedFileName`.
pub(super) fn file_name(href: &str) -> Option<String> {
    let path = path(href, true, true).ok()?;
    let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAG: &str = r#"<attached-file path="a/b.txt" name="b.txt" />"#;

    #[test]
    fn only_a_standalone_tag_grants_its_path() {
        let grants = |text: &str, path: &str| attachment_name(text, path);
        assert_eq!(
            grants(&format!("hi\n\n{TAG}"), "./a/x/../b.txt").as_deref(),
            Some("b.txt")
        );
        assert_eq!(grants(&format!("hi {TAG}"), "a/b.txt"), None);
        assert_eq!(grants(&format!("```\n{TAG}\n```"), "a/b.txt"), None);
        assert_eq!(grants(&format!("    {TAG}"), "a/b.txt"), None);
        assert_eq!(grants(&format!("<!--\n\n{TAG}"), "a/b.txt"), None);
        assert_eq!(grants(&format!("hi\n\n{TAG}"), "a/c.txt"), None);
        assert_eq!(grants(&format!("a `b\n{TAG}\nc` d"), "a/b.txt"), None);
    }

    #[test]
    fn a_bot_message_names_a_file_only_through_a_rendered_link() {
        assert!(references_file(
            "[r](out/report.md)",
            "./out/x/../report.md"
        ));
        assert!(references_file(
            "saved to /tmp/out/report.md",
            "/tmp/out/report.md"
        ));
        assert!(!references_file("`[r](out/report.md)`", "out/report.md"));
        assert!(!references_file("report.md", "report.md"));
        assert!(!references_file("[r](//host/a.md)", "//host/a.md"));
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
