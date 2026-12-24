//! The stored attachments a conversation row names, as pinned Node's `attachmentNames` reads them.

use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

pub(super) static TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^<attached-(image|file)[\t ]+path="([^"\r\n]*)"(?:[\t ]+name="[^"\r\n]*")?[\t ]*/>[\t ]*$"#)
        .expect("attached tag")
});
static ENTITY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"&(quot|lt|gt|amp);|&#(9|10|13);").expect("entity"));
static TYPE_ONE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^ {0,3}<(script|pre|style|textarea)(?:[\t ]|>|$)").expect("type one")
});
static PASTED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^<pasted-text(?:[\t >]|$)").expect("pasted"));
static BANG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^<![A-Za-z]").expect("bang"));
static TYPE_SIX: LazyLock<Regex> = LazyLock::new(|| {
    let tags = "address|article|aside|base|basefont|blockquote|body|caption|center|col|colgroup|dd|details|dialog|dir|div|dl|dt|fieldset|figcaption|figure|footer|form|frame|frameset|h[1-6]|head|header|hr|html|iframe|legend|li|link|main|menu|menuitem|nav|noframes|ol|optgroup|option|p|param|search|section|summary|table|tbody|td|tfoot|th|thead|title|tr|track|ul";
    Regex::new(&format!(r"(?i)^ {{0,3}}</?(?:{tags})(?:[\t ]|/?>|$)")).expect("type six")
});
static TYPE_SEVEN: LazyLock<Regex> = LazyLock::new(|| {
    let attribute =
        r#"(?:[\t ]+[A-Za-z_:][A-Za-z0-9_.:-]*(?:[\t ]*=[\t ]*(?:[^\s"'=<>`]+|'[^']*'|"[^"]*"))?)"#;
    Regex::new(&format!(
        r"^ {{0,3}}(?:<[A-Za-z][A-Za-z0-9-]*{attribute}*[\t ]*/?>|</[A-Za-z][A-Za-z0-9-]*[\t ]*>)[\t ]*$"
    ))
    .expect("type seven")
});

enum Block {
    UntilBlank,
    UntilToken(String),
}

fn blank(text: &str) -> bool {
    text.bytes().all(|byte| matches!(byte, b'\t' | b' '))
}

pub(super) fn decode(value: &str) -> String {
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

/// A fence's marker character, its run length, and what follows the run.
fn fence_marker(line: &str) -> Option<(char, usize, &str)> {
    let indent = line
        .bytes()
        .take(4)
        .take_while(|byte| *byte == b' ')
        .count();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let marker = rest.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let length = rest.chars().take_while(|c| *c == marker).count();
    (length >= 3).then(|| (marker, length, &rest[length..]))
}

fn block_starting(line: &str) -> Option<Block> {
    let lower = line.to_lowercase();
    if let Some(start) = lower.find("<!--")
        && !lower[start + 4..].contains("-->")
    {
        return Some(Block::UntilToken("-->".into()));
    }
    let indent = line
        .bytes()
        .take(3)
        .take_while(|byte| *byte == b' ')
        .count();
    let content = &line[indent..];
    if content.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
        return None;
    }
    let lower_content = content.to_lowercase();
    let until = |token: &str, found: bool| (!found).then(|| Block::UntilToken(token.into()));
    if PASTED.is_match(content) {
        return until("</pasted-text>", lower_content.contains("</pasted-text>"));
    }
    if let Some(caps) = TYPE_ONE.captures(line) {
        let token = format!("</{}>", caps[1].to_lowercase());
        let found = lower.contains(&token);
        return until(&token, found);
    }
    if let Some(rest) = lower_content.strip_prefix("<?") {
        return until("?>", rest.contains("?>"));
    }
    if let Some(rest) = lower_content.strip_prefix("<![cdata[") {
        return until("]]>", rest.contains("]]>"));
    }
    if BANG.is_match(content) {
        return until(">", content[2..].contains('>'));
    }
    (TYPE_SIX.is_match(line) || TYPE_SEVEN.is_match(line)).then_some(Block::UntilBlank)
}

/// The paths of the `<attached-…/>` lines of a message that are not inside a fence or an HTML block: images first, then files.
pub fn attached_paths(text: &str) -> Vec<String> {
    let (mut images, mut files) = (Vec::new(), Vec::new());
    let mut fence: Option<(char, usize)> = None;
    let mut block: Option<Block> = None;
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let marker = fence_marker(line);
        if let Some((open, length)) = fence {
            if let Some((found, run, rest)) = marker
                && found == open
                && run >= length
                && blank(rest)
            {
                fence = None;
            }
        } else if let Some(open) = &block {
            let closed = match open {
                Block::UntilBlank => blank(line),
                Block::UntilToken(token) => line.to_lowercase().contains(token.as_str()),
            };
            if closed {
                block = None;
            }
        } else if let Some((marker, length, _)) = marker {
            fence = Some((marker, length));
        } else {
            let path = TAG
                .captures(line)
                .map(|caps| (caps[1].to_owned(), decode(&caps[2])));
            match path {
                Some((kind, path)) if !path.is_empty() => {
                    if kind == "image" {
                        images.push(path)
                    } else {
                        files.push(path)
                    }
                }
                _ => block = block_starting(line),
            }
        }
    }
    images.extend(files);
    images
}

/// Node's `ATTACHMENT_NAME`.
pub fn stored_name(name: &str) -> bool {
    let Some((stem, extension)) = name.split_once('.') else {
        return false;
    };
    (1..=80).contains(&stem.len())
        && stem
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        && (1..=10).contains(&extension.len())
        && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// The attachment file names a row holds under `<data_dir>/attachments/`, in the order Node lists them.
pub fn row_names(row: &Value, data_dir: &str) -> Vec<String> {
    let slashed = data_dir.replace('\\', "/");
    let root = format!(
        "{}/attachments/",
        slashed.strip_suffix('/').unwrap_or(&slashed)
    );
    let mut paths: Vec<String> = row["attachments"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|attachment| attachment["path"].as_str().unwrap_or("").to_owned())
        .collect();
    if let Some(text) = row["text"].as_str()
        && text.contains("<attached-")
    {
        paths.extend(attached_paths(text));
    }
    paths
        .iter()
        .filter_map(|path| {
            path.replace('\\', "/")
                .strip_prefix(&root)
                .map(str::to_owned)
        })
        .filter(|name| stored_name(name))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tags_in_fences_and_html_blocks_name_nothing() {
        let text = "<attached-file path=\"/d/attachments/a-1.txt\"/>\n```\n<attached-file path=\"/d/attachments/b-2.txt\"/>\n```\n<div>\n<attached-file path=\"/d/attachments/c-3.txt\"/>\n</div>\n";
        assert_eq!(attached_paths(text), ["/d/attachments/a-1.txt"]);
    }

    #[test]
    fn images_come_before_files() {
        let text = "<attached-file path=\"/d/attachments/f-1.txt\"/>\n<attached-image path=\"/d/attachments/i-2.png\"/>\n";
        assert_eq!(
            attached_paths(text),
            ["/d/attachments/i-2.png", "/d/attachments/f-1.txt"]
        );
    }

    #[test]
    fn a_row_names_only_files_directly_under_the_attachments_folder() {
        let row = json!({
            "text": "<attached-file path=\"/d/attachments/a-1.txt\"/>\n<attached-file path=\"/d/attachments/../x-2.txt\"/>",
            "attachments": [{"path": "/d/attachments/b-2.png"}, {"path": "/d/attachments/sub/c-3.png"}, {"path": "/other/attachments/d-4.png"}, {}],
        });
        assert_eq!(row_names(&row, "/d"), ["b-2.png", "a-1.txt"]);
        assert_eq!(row_names(&row, "/d/"), ["b-2.png", "a-1.txt"]);
    }

    #[test]
    fn a_stored_name_has_a_short_name_and_extension() {
        assert!(stored_name("a-1.txt"));
        for refused in [
            "",
            "a.b.c",
            ".x",
            "a b.txt",
            "../a.txt",
            "a.txt/",
            &format!("{}.txt", "a".repeat(81)),
            "a.abcdefghijk",
        ] {
            assert!(!stored_name(refused), "{refused}");
        }
    }
}
