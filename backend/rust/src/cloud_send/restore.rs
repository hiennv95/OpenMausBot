//! `restorePaths(source, destination).message(row)` of server/workspace-backup-paths.ts for a POSIX destination: the paths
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
/// JavaScript's `\s`.
const JS_SPACE: &str = r"\t\n\x0B\x0C\r \x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}\x{feff}";
const DEVICES: [&str; 4] = ["con", "prn", "aux", "nul"];

/// Why a row's paths cannot be moved here exactly as Node moves them.
#[derive(Debug)]
pub struct Unsupported;

/// `WINDOWS_ROOT` of server/workspace-backup-paths.ts.
fn windows(path: &str) -> bool {
    let separator = |c: char| matches!(c, '\\' | '/');
    let mut chars = path.chars();
    match (chars.next(), chars.next(), chars.next()) {
        (Some(drive), Some(':'), Some(next)) if drive.is_ascii_alphabetic() && separator(next) => {
            true
        }
        (Some('\\'), Some('\\'), _) => {
            let rest = &path[2..];
            let host = rest.find(separator).filter(|at| *at > 0);
            host.is_some_and(|at| rest[at..].chars().nth(1).is_some_and(|c| !separator(c)))
        }
        _ => false,
    }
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
    /// A block quote or list item line: whether it leaves a paragraph open that the lines below continue, and whether it can
    /// break into a paragraph.
    Container(bool, bool),
    /// The first line of an HTML block that a blank line ends and that may break into a paragraph.
    Html,
    Other,
}

/// `>` or a list marker, one space, then what it holds. Nesting and deeper indentation are not read.
static CONTAINER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(> ?|(?:[-*+]|[0-9]{1,9}[.)]) )([^ \t].*|)$").expect("container pattern")
});
static HTML_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^</?(?:blockquote|details|div|li|ol|p|section|summary|table|td|tr|ul)(?:[ \t>]|/>|$)",
    )
    .expect("html block pattern")
});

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
    if let Some(found) = CONTAINER.captures(line) {
        // A quote breaks into any paragraph; an item only with something in it, and a numbered one only as number 1.
        let quote = line.starts_with('>');
        let content = &found[2];
        let numbered = digits == 0 || &line[..digits] == "1";
        return match classify(content) {
            Line::Blank | Line::Tag => {
                Line::Container(false, quote || numbered && !content.is_empty())
            }
            Line::Plain => Line::Container(true, quote || numbered),
            _ => Line::Other,
        };
    }
    if HTML_BLOCK.is_match(line) {
        return Line::Html;
    }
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
    folded: bool,
    destination: String,
}

impl Paths {
    /// None when the folders are the same: nothing moves. A Windows sender's folder is read with its case folded; this server's own
    /// folder is a POSIX one, a Windows one is refused.
    pub fn new(source: &str, destination: &str) -> Result<Option<Self>, Unsupported> {
        if source == destination {
            return Ok(None);
        }
        if windows(destination) {
            return Err(Unsupported);
        }
        let root = source.replace('\\', "/");
        Ok(Some(Self {
            root: root.strip_suffix('/').unwrap_or(&root).to_owned(),
            folded: windows(source),
            destination: destination.to_owned(),
        }))
    }

    /// What is below the sender's folder in a path, `None` when it is not in it.
    fn inside(&self, value: &str) -> Option<String> {
        let fold = |text: &str| {
            if self.folded {
                text.to_lowercase()
            } else {
                text.to_owned()
            }
        };
        let units: Vec<u16> = value.replace('\\', "/").encode_utf16().collect();
        let length = self.root.encode_utf16().count();
        if units.len() < length
            || fold(&String::from_utf16(&units[..length]).ok()?) != fold(&self.root)
        {
            return None;
        }
        if units.len() == length {
            return Some(String::new());
        }
        (units[length] == u16::from(b'/')).then(|| String::from_utf16_lossy(&units[length + 1..]))
    }

    fn rebase(&self, value: &str) -> String {
        match self.inside(value) {
            None => value.to_owned(),
            Some(suffix) if suffix.is_empty() => self.destination.clone(),
            Some(suffix) if !valid_relative(&suffix) => value.to_owned(),
            Some(suffix) if self.destination.ends_with('/') => {
                format!("{}{suffix}", self.destination)
            }
            Some(suffix) => format!("{}/{suffix}", self.destination),
        }
    }

    pub fn fields(&self, value: &mut Value) {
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

    /// `text` of the same function: the sender's folder named in prose, with what follows it, becomes this one's.
    pub fn text(&self, value: &str) -> Result<String, Unsupported> {
        let separators = if self.folded { r"[\\/]+" } else { "/+" };
        let name = if self.folded {
            format!(r#"[^{JS_SPACE}"'`<>|\\/]+"#)
        } else {
            format!(r#"[^{JS_SPACE}"'`<>|/]+"#)
        };
        let root = self
            .root
            .split('/')
            .map(regex::escape)
            .collect::<Vec<_>>()
            .join(separators);
        let case = if self.folded { "(?i)" } else { "" };
        let pattern = format!(
            r#"{case}{root}((?:{separators}{name})*(?:{separators})?)([.,;:!?)\]}}]*)([{JS_SPACE}"'`<>|]|$)"#
        );
        let (Ok(mention), Ok(runs)) = (Regex::new(&pattern), Regex::new(separators)) else {
            return Err(Unsupported);
        };
        let mut out = String::new();
        let (mut done, mut at) = (0, 0);
        while at <= value.len() {
            let Some(found) = mention.captures_at(value, at) else {
                break;
            };
            let whole = found.get(0).expect("whole match");
            let after_word = value[..whole.start()]
                .chars()
                .next_back()
                .is_some_and(|before| before.is_ascii_alphanumeric() || "_.\\/-".contains(before));
            if after_word || whole.is_empty() {
                at = whole.start()
                    + value[whole.start()..]
                        .chars()
                        .next()
                        .map_or(1, char::len_utf8);
                continue;
            }
            out.push_str(&value[done..whole.start()]);
            out.push_str(&self.destination);
            out.push_str(&runs.replace_all(&found[1], "/"));
            out.push_str(&found[2]);
            out.push_str(&found[3]);
            done = whole.end();
            at = whole.end();
        }
        out.push_str(&value[done..]);
        Ok(out)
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
        // Inside a quote's or item's paragraph, which the lines below continue without its marker.
        let mut lazy = false;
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
                // Only a blank line ends such an HTML block; anything else is its text.
                match kind {
                    Line::Blank => settle(&mut block, &mut out),
                    _ => block.push(at),
                }
                continue;
            }
            match kind {
                Line::Blank => (paragraph, lazy) = (false, false),
                Line::Plain => paragraph = !lazy,
                Line::Fence(marker, length) => {
                    fence = Some((marker, length));
                    (paragraph, lazy) = (false, false);
                }
                Line::Container(open, interrupts) => {
                    if paragraph && !interrupts {
                        return Err(Unsupported);
                    }
                    (paragraph, lazy) = (false, open);
                }
                Line::Html => {
                    (paragraph, lazy) = (false, false);
                    block.push(at);
                }
                Line::Tag if lazy => {}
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
        assert!(moved(&format!("    code\n\n{inside}")).is_err());
        assert!(moved(&format!("{inside}\r\nx")).is_err());
        assert!(moved(&format!("hi\n2. two\n{inside}")).is_err());
        assert_eq!(
            moved(&format!("    code\n\n{outside}")).unwrap(),
            format!("    code\n\n{outside}")
        );
    }

    #[test]
    fn a_tag_inside_a_quote_a_list_or_html_stays_and_one_after_it_moves() {
        let tag = r#"<attached-image path="/from/data/attachments/a.png" />"#;
        let moved_tag = r#"<attached-image path="/to/data/attachments/a.png" />"#;
        for kept in [
            format!("> {tag}"),
            format!("> said\n{tag}"),
            format!("- {tag}"),
            format!("1. one\n{tag}"),
            format!("<div>\n{tag}\n</div>"),
            format!("{tag}\n> said"),
        ] {
            assert_eq!(moved(&kept).unwrap(), kept);
        }
        for before in ["> said\n\n", "- one\n\n", "<div>\n\n", ">\n", "> <br>x\n\n"] {
            if before.contains("<br>") {
                assert!(moved(&format!("{before}{tag}")).is_err());
                continue;
            }
            assert_eq!(
                moved(&format!("{before}{tag}")).unwrap(),
                format!("{before}{moved_tag}")
            );
        }
        assert_eq!(
            moved(&format!("- {tag}\n{tag}")).unwrap(),
            format!("- {tag}\n{moved_tag}")
        );
    }

    #[test]
    fn a_folder_named_in_prose_moves_where_it_stands_alone() {
        let paths = Paths::new("/from/data", "/to/data").unwrap().unwrap();
        assert_eq!(
            paths
                .text("Read /from/data/a.txt, /from/data//b and (/from/data).")
                .unwrap(),
            "Read /to/data/a.txt, /to/data/b and (/to/data)."
        );
        for kept in ["x/from/data/a", "/from/database", "./from/data"] {
            assert_eq!(paths.text(kept).unwrap(), kept);
        }
        let windows = Paths::new(r"C:\Me", "/to/data").unwrap().unwrap();
        assert_eq!(
            windows.text(r"see c:\ME\a.txt").unwrap(),
            "see /to/data/a.txt"
        );
    }

    #[test]
    fn a_windows_folder_is_read_as_the_pinned_pattern_reads_it() {
        for yes in [r"C:\x", "c:/x", r"\\host\share", r"\\h/s\x"] {
            assert!(windows(yes), "{yes}");
        }
        for no in [
            "C:",
            r"C:x",
            r"\\host",
            r"\\host\",
            r"\\\share\x",
            "/a/b",
            r"1:\x",
            "",
        ] {
            assert!(!windows(no), "{no}");
        }
    }

    #[test]
    fn a_windows_folder_folds_case_and_reads_both_separators() {
        let paths = Paths::new(r"C:\Users\Me\", "/to/data").unwrap().unwrap();
        assert_eq!(paths.rebase(r"c:/USERS/me\a\b.png"), "/to/data/a/b.png");
        assert_eq!(paths.rebase(r"C:\Users\Me"), "/to/data");
        assert_eq!(paths.rebase(r"C:\Users\Mex\a"), r"C:\Users\Mex\a");
        assert_eq!(paths.rebase(r"C:\Users\Me\con.txt"), r"C:\Users\Me\con.txt");
        let posix = Paths::new("/From/data", "/to/data").unwrap().unwrap();
        assert_eq!(posix.rebase("/from/data/a"), "/from/data/a");
    }
}
