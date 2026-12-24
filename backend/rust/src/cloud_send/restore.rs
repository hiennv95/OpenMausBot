//! `restorePaths(source, destination).message(row)` of server/workspace-backup-paths.ts for two POSIX folders: the paths
//! a sent row keeps in its attachment fields move from the sender's folder to this one's.

use super::transcript::{TAG, decode};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

const PATH_KEYS: [&str; 12] = [
    "cwd",
    "pinnedCwd",
    "workspace",
    "configDir",
    "profileDirectory",
    "agentDir",
    "dataDir",
    "home",
    "cli",
    "path",
    "filePath",
    "localPath",
];
const FIELDS: [&str; 5] = ["attachments", "images", "fileAttachments", "file", "card"];
const DEVICES: [&str; 4] = ["con", "prn", "aux", "nul"];

/// Why a row's paths cannot be moved here exactly as Node moves them.
#[derive(Debug)]
pub struct Unsupported;

fn windows(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/'))
        || path.starts_with("\\\\")
}

fn reserved(part: &str) -> bool {
    let name = part.split('.').next().unwrap_or(part).to_ascii_lowercase();
    DEVICES.contains(&name.as_str())
        || (name.len() == 4
            && (name.starts_with("com") || name.starts_with("lpt"))
            && matches!(name.as_bytes()[3], b'1'..=b'9'))
}

fn valid_relative(path: &str) -> bool {
    !path.is_empty()
        && path.encode_utf16().count() <= 4096
        && !path.starts_with('/')
        && !path.contains(['\\', '\0', ':'])
        && path.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.ends_with(['.', ' '])
                && !reserved(part)
        })
}

static TAG_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(<attached-(?:image|file)[\t ]+path=")([^"\r\n]*)(")"#).expect("tag path")
});

/// `escapeAttribute` of src/lib/composer-attachments.ts.
fn escape_attribute(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\t', "&#9;")
        .replace('\r', "&#13;")
        .replace('\n', "&#10;")
}

/// What a line is to the part of Markdown this server reads: the tag alone on its line, a line that cannot start or
/// change a block, a fence, or something else it does not read.
enum Line {
    Blank,
    Tag,
    Plain,
    Fence(char, usize),
    Other,
}

fn classify(line: &str) -> Line {
    if line.is_empty() {
        return Line::Blank;
    }
    if TAG.is_match(line) {
        return Line::Tag;
    }
    if let Some(marker) = line.chars().next().filter(|c| matches!(c, '`' | '~')) {
        let run = line.chars().take_while(|c| *c == marker).count();
        let info = &line[run..];
        return if run >= 3 && info.chars().all(|c| c.is_ascii_alphanumeric()) {
            Line::Fence(marker, run)
        } else {
            Line::Other
        };
    }
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    let plain = line
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
        && line
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " .,;:!?'-".contains(c))
        && !(digits > 0 && line[digits..].starts_with('.'));
    if plain { Line::Plain } else { Line::Other }
}

fn closes(line: &str, marker: char, length: usize) -> bool {
    let run = line.chars().take_while(|c| *c == marker).count();
    run >= length && line[run..].bytes().all(|byte| byte == b' ')
}

pub struct Paths {
    root: String,
    destination: String,
}

impl Paths {
    /// None when the folders are the same: nothing moves.
    pub fn new(source: &str, destination: &str) -> Result<Option<Self>, Unsupported> {
        if source == destination {
            return Ok(None);
        }
        if windows(source) || windows(destination) || source.contains('\\') {
            return Err(Unsupported);
        }
        Ok(Some(Self {
            root: source.trim_end_matches('/').to_owned(),
            destination: destination.trim_end_matches('/').to_owned(),
        }))
    }

    fn rebase(&self, value: &str) -> String {
        let normalized = value.replace('\\', "/");
        let suffix = match normalized.strip_prefix(&self.root) {
            Some("") => "",
            Some(rest) => match rest.strip_prefix('/') {
                Some(suffix) => suffix,
                None => return value.to_owned(),
            },
            None => return value.to_owned(),
        };
        if suffix.is_empty() {
            return self.destination.clone();
        }
        if !valid_relative(suffix) {
            return value.to_owned();
        }
        format!("{}/{suffix}", self.destination)
    }

    fn fields(&self, value: &mut Value) {
        match value {
            Value::Array(items) => items.iter_mut().for_each(|item| self.fields(item)),
            Value::Object(object) => {
                for (key, item) in object.iter_mut() {
                    match item {
                        Value::String(text) if PATH_KEYS.contains(&key.as_str()) => {
                            *text = self.rebase(text);
                        }
                        Value::Array(_) | Value::Object(_) => self.fields(item),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    /// The text of a message with the paths of its attachment tags moved, as Node's `message` moves those that its Markdown
    /// parser reads as HTML standing alone. A text whose tags would not change is returned as it is; one that has a tag to
    /// change is read only where this server is sure what the parser makes of its lines (see `classify`), else refused.
    fn tags(&self, text: &str) -> Result<String, Unsupported> {
        let moved = |encoded: &str| {
            let path = decode(encoded);
            (!path.is_empty() && escape_attribute(&path) == encoded)
                .then(|| self.rebase(&path))
                .filter(|moved| *moved != path)
        };
        if !TAG_PATH
            .captures_iter(text)
            .any(|found| moved(&found[2]).is_some())
        {
            return Ok(text.to_owned());
        }
        if text.contains(['\r', '\0']) {
            return Err(Unsupported);
        }
        let rewrite = |line: &str| {
            TAG_PATH
                .replace(line, |found: &regex::Captures| match moved(&found[2]) {
                    Some(path) => format!("{}{}{}", &found[1], escape_attribute(&path), &found[3]),
                    None => found[0].to_owned(),
                })
                .into_owned()
        };
        let path_given = |line: &str| {
            TAG.captures(line)
                .is_some_and(|found| !decode(&found[2]).is_empty())
        };
        let lines: Vec<&str> = text.split('\n').collect();
        let mut out: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
        let mut fence: Option<(char, usize)> = None;
        let mut paragraph = false;
        let mut block: Vec<usize> = Vec::new();
        let settle = |block: &mut Vec<usize>, out: &mut Vec<String>| {
            if !block.is_empty() && block.iter().all(|at| path_given(lines[*at])) {
                for at in block.iter() {
                    out[*at] = rewrite(lines[*at]);
                }
            }
            block.clear();
        };
        for (at, line) in lines.iter().enumerate() {
            if let Some((marker, length)) = fence {
                if closes(line, marker, length) {
                    fence = None;
                }
                continue;
            }
            let kind = classify(line);
            if !block.is_empty() {
                match kind {
                    Line::Blank => settle(&mut block, &mut out),
                    Line::Tag | Line::Plain => block.push(at),
                    Line::Fence(..) | Line::Other => return Err(Unsupported),
                }
                continue;
            }
            match kind {
                Line::Blank => paragraph = false,
                Line::Plain => paragraph = true,
                Line::Fence(marker, length) => {
                    fence = Some((marker, length));
                    paragraph = false;
                }
                Line::Tag if paragraph => {
                    if path_given(line) {
                        out[at] = rewrite(line);
                    }
                }
                Line::Tag => block.push(at),
                Line::Other => return Err(Unsupported),
            }
        }
        settle(&mut block, &mut out);
        Ok(out.join("\n"))
    }

    /// Moves the paths of a row's attachment fields and of the tags in its text; refuses a text this server cannot read as Node's Markdown parser does.
    pub fn message(&self, row: &mut Value) -> Result<(), Unsupported> {
        if let Some(text) = row["text"]
            .as_str()
            .filter(|text| text.contains("<attached-"))
        {
            row["text"] = Value::String(self.tags(text)?);
        }
        for field in FIELDS {
            if let Some(value) = row.get_mut(field) {
                self.fields(value);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moved(text: &str) -> Result<String, Unsupported> {
        Paths::new("/from/data", "/to/data")
            .unwrap_or(None)
            .expect("two folders")
            .tags(text)
    }

    #[test]
    fn a_tag_on_its_own_between_blank_lines_or_after_text_moves_and_one_in_a_block_with_text_does_not()
     {
        let tag = r#"<attached-image path="/from/data/attachments/a.png" />"#;
        let moved_tag = r#"<attached-image path="/to/data/attachments/a.png" />"#;
        assert_eq!(
            moved(&format!("{tag}\n\nhi")).unwrap(),
            format!("{moved_tag}\n\nhi")
        );
        assert_eq!(
            moved(&format!("hi\n{tag}")).unwrap(),
            format!("hi\n{moved_tag}")
        );
        assert_eq!(moved(&format!("{tag}\nhi")).unwrap(), format!("{tag}\nhi"));
        assert_eq!(
            moved(&format!("```\n{tag}\n```")).unwrap(),
            format!("```\n{tag}\n```")
        );
        assert_eq!(
            moved(&format!("{tag}\n{tag}")).unwrap(),
            format!("{moved_tag}\n{moved_tag}")
        );
    }

    #[test]
    fn a_text_whose_lines_are_not_all_read_is_refused_only_when_a_tag_would_move() {
        let inside = r#"<attached-file path="/from/data/attachments/a.txt" />"#;
        let outside = r#"<attached-file path="/else/a.txt" />"#;
        assert!(moved(&format!("> quote\n\n{inside}")).is_err());
        assert!(moved(&format!("{inside}\r\nx")).is_err());
        assert_eq!(
            moved(&format!("> quote\n\n{outside}")).unwrap(),
            format!("> quote\n\n{outside}")
        );
    }
}
