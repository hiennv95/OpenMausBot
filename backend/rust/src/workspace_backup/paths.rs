//! `restoreWorkspacePaths` (server/workspace-backup-paths.ts) for a backup made on a Unix computer and restored on one:
//! paths in the source data folder (and, when both are default folders under different home folders, in the old home
//! folder) are moved to the destination. A backup made on Windows, and attachment tags in message text that the
//! Markdown parser Node uses could read another way, are refused before anything is written.
use super::BackupError;
use super::export::refuse;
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

static TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^<attached-(image|file)[\t ]+path="([^"\r\n]*)"(?:[\t ]+name="([^"\r\n]*)")?[\t ]*/>[\t ]*$"#).expect("a fixed pattern")
});
static TAG_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(<attached-(?:image|file)[\t ]+path=")([^"\r\n]*)(")"#).expect("a fixed pattern")
});

fn js_space(c: char) -> bool {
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

fn windows_root(path: &str) -> bool {
    let b = path.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/'))
        || path.starts_with("\\\\")
}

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

fn decode_attribute(value: &str) -> String {
    static ENTITY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"&(quot|lt|gt|amp);|&#(9|10|13);").expect("a fixed pattern"));
    ENTITY
        .replace_all(value, |c: &regex::Captures| {
            match (c.get(1).map(|m| m.as_str()), c.get(2).map(|m| m.as_str())) {
                (Some("quot"), _) => "\"",
                (Some("lt"), _) => "<",
                (Some("gt"), _) => ">",
                (Some("amp"), _) => "&",
                (_, Some("9")) => "\t",
                (_, Some("10")) => "\n",
                _ => "\r",
            }
            .to_owned()
        })
        .into_owned()
}

struct Rebase {
    source: String,
    destination: String,
    root: String,
    valid: fn(&str) -> bool,
}

impl Rebase {
    fn new(source: &str, destination: &str, valid: fn(&str) -> bool) -> Self {
        let normalized = source.replace('\\', "/");
        let root = normalized
            .strip_suffix('/')
            .unwrap_or(&normalized)
            .to_owned();
        Self {
            source: source.to_owned(),
            destination: destination.to_owned(),
            root,
            valid,
        }
    }

    fn inside(&self, value: &str) -> Option<String> {
        let normalized = value.replace('\\', "/");
        let rest = normalized.strip_prefix(self.root.as_str())?;
        if rest.is_empty() {
            return Some(String::new());
        }
        rest.strip_prefix('/').map(str::to_owned)
    }

    fn rebase(&self, value: &str) -> String {
        match self.inside(value) {
            None => value.to_owned(),
            Some(suffix) if !suffix.is_empty() && !(self.valid)(&suffix) => value.to_owned(),
            Some(suffix) if suffix.is_empty() => self.destination.clone(),
            Some(suffix) => format!("{}/{suffix}", self.destination),
        }
    }

    fn fields(&self, value: &mut Value) {
        match value {
            Value::Array(items) => items.iter_mut().for_each(|item| self.fields(item)),
            Value::Object(map) => {
                for (key, item) in map.iter_mut() {
                    match item {
                        Value::Array(_) | Value::Object(_) => self.fields(item),
                        Value::String(text) if PATH_KEYS.contains(&key.as_str()) => {
                            *text = self.rebase(text)
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    /// The end of a mention of the root at `start` (the root, any further path, and a place a path can end), or none.
    fn mention_end(&self, text: &str, start: usize) -> Option<(usize, usize)> {
        let mut at = start;
        for (index, part) in self.root.split('/').enumerate() {
            if index > 0 {
                let slashes = text[at..].bytes().take_while(|b| *b == b'/').count();
                if slashes == 0 {
                    return None;
                }
                at += slashes;
            }
            text[at..].strip_prefix(part)?;
            at += part.len();
        }
        let root_end = at;
        let name =
            |c: char| !(js_space(c) || matches!(c, '"' | '\'' | '`' | '<' | '>' | '|' | '/'));
        loop {
            let slashes = text[at..].bytes().take_while(|b| *b == b'/').count();
            let length: usize = text[at + slashes..]
                .chars()
                .take_while(|c| name(*c))
                .map(char::len_utf8)
                .sum();
            if slashes == 0 || length == 0 {
                at += slashes;
                break;
            }
            at += slashes + length;
        }
        let tail = text[at..].trim_start_matches(['.', ',', ';', ':', '!', '?', ')', ']', '}']);
        match tail.chars().next() {
            None => Some((root_end, at)),
            Some(c) if js_space(c) || matches!(c, '"' | '\'' | '`' | '<' | '>' | '|') => {
                Some((root_end, at))
            }
            _ => None,
        }
    }

    fn text(&self, value: &str) -> String {
        if self.source == self.destination {
            return value.to_owned();
        }
        let mut out = String::new();
        let (mut copied, mut at) = (0, 0);
        while at < value.len() {
            let c = value[at..].chars().next().expect("a character");
            let word_before = value[..at].chars().next_back().is_some_and(|p| {
                p.is_ascii_alphanumeric() || matches!(p, '_' | '.' | '\\' | '/' | '-')
            });
            if let Some((root_end, end)) = (!word_before)
                .then(|| self.mention_end(value, at))
                .flatten()
            {
                out.push_str(&value[copied..at]);
                out.push_str(&self.destination);
                let mut slash = false;
                for r in value[root_end..end].chars() {
                    if r != '/' || !slash {
                        out.push(r);
                    }
                    slash = r == '/';
                }
                copied = end;
                at = end;
            } else {
                at += c.len_utf8();
            }
        }
        out.push_str(&value[copied..]);
        out
    }

    /// The paths of attachment tags that stand on a line of their own, between blank lines, outside a code fence. A tag
    /// beside other text can be a paragraph's inline HTML or part of a larger HTML block, which only Node's Markdown
    /// parser tells apart: where that would change the text, the restore is refused.
    fn tags(&self, text: &str) -> Result<String, BackupError> {
        if !text.contains("<attached-") {
            return Ok(text.to_owned());
        }
        let lines: Vec<&str> = text.split('\n').collect();
        let blank = |line: &str| line.trim_matches([' ', '\t', '\r']).is_empty();
        let tag = |line: &str| TAG.is_match(line.strip_suffix('\r').unwrap_or(line));
        let mut fence: Option<(char, usize)> = None;
        let mut raw: Option<&[&str]> = None;
        let mut out: Vec<String> = Vec::with_capacity(lines.len());
        for (i, line) in lines.iter().enumerate() {
            if fence.is_none() && raw.is_none() {
                raw = raw_html(line);
            }
            if let Some(ends) = raw {
                let lower = line.to_ascii_lowercase();
                if ends.iter().any(|end| lower.contains(end)) {
                    raw = None;
                }
                out.push((*line).to_owned());
                continue;
            }
            let marker = fence_marker(line.strip_suffix('\r').unwrap_or(line));
            if let Some((c, n)) = fence {
                if marker.is_some_and(|(mc, mn, rest)| {
                    mc == c && mn >= n && rest.trim_matches([' ', '\t']).is_empty()
                }) {
                    fence = None;
                }
                out.push((*line).to_owned());
            } else if let Some((c, n, _)) = marker {
                fence = Some((c, n));
                out.push((*line).to_owned());
            } else if !tag(line) {
                out.push((*line).to_owned());
            } else {
                let rewritten = TAG_PATH.replace(line, |c: &regex::Captures| {
                    let encoded = &c[2];
                    let path = decode_attribute(encoded);
                    if path.is_empty() || escape_attribute(&path) != encoded {
                        return c[0].to_owned();
                    }
                    format!(
                        "{}{}{}",
                        &c[1],
                        escape_attribute(&self.rebase(&path)),
                        &c[3]
                    )
                });
                if rewritten != *line {
                    let before = i == 0 || blank(lines[i - 1]) || tag(lines[i - 1]);
                    let after = lines.get(i + 1).is_none_or(|next| blank(next) || tag(next));
                    if !(before && after) {
                        return refuse(
                            "A message holds an attachment tag beside other text, which only the Node server reads safely, so this server does not restore its paths.",
                        );
                    }
                }
                out.push(rewritten.into_owned());
            }
        }
        Ok(out.join("\n"))
    }
}

/// What ends the HTML block that begins on this line, for the blocks a blank line does not end (CommonMark 0.31, kinds 1 to 5).
fn raw_html(line: &str) -> Option<&'static [&'static str]> {
    let start = line.trim_start_matches(' ');
    if line.len() - start.len() > 3 {
        return None;
    }
    let inner = start.strip_prefix('<')?.to_ascii_lowercase();
    if inner.starts_with("!--") {
        return Some(&["-->"]);
    }
    if inner.starts_with('?') {
        return Some(&["?>"]);
    }
    if inner.starts_with("![cdata[") {
        return Some(&["]]>"]);
    }
    if let Some(declaration) = inner.strip_prefix('!') {
        return declaration
            .starts_with(|c: char| c.is_ascii_alphabetic())
            .then_some(&[">"]);
    }
    ["pre", "script", "style", "textarea"]
        .iter()
        .filter_map(|name| inner.strip_prefix(name))
        .any(|rest| rest.is_empty() || rest.starts_with([' ', '\t', '\r', '>']))
        .then_some(&["</pre>", "</script>", "</style>", "</textarea>"])
}

fn fence_marker(line: &str) -> Option<(char, usize, &str)> {
    let indent = line.bytes().take(4).take_while(|b| *b == b' ').count();
    if indent > 3 {
        return None;
    }
    let marker = line[indent..]
        .chars()
        .next()
        .filter(|c| matches!(c, '`' | '~'))?;
    let length = line[indent..].chars().take_while(|c| *c == marker).count();
    (length >= 3).then(|| (marker, length, &line[indent + length..]))
}

/// `restorePaths`, and from the old home folder to the new one when the two data folders are the default ones in different homes.
pub struct RestorePaths {
    main: Rebase,
    home: Option<Rebase>,
}

fn same_kind(path: &str) -> bool {
    !path.contains('\0')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn home_of(data_dir: &str) -> Option<&str> {
    data_dir
        .strip_suffix("/.openmausbot")
        .filter(|home| !home.is_empty())
}

fn user_home(home: &str) -> bool {
    let one = |prefix: &str| {
        home.strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && !rest.contains('/'))
    };
    one("/Users/") || one("/home/")
}

impl RestorePaths {
    pub fn new(source: &str, destination: &str) -> Result<Self, BackupError> {
        if windows_root(source) || windows_root(destination) {
            return refuse(
                "This backup was made on a Windows computer; this server cannot restore it yet.",
            );
        }
        let main = Rebase::new(source, destination, crate::bot_move_files::valid_relative);
        let home = match (home_of(source), home_of(destination)) {
            (Some(from), Some(to)) if user_home(from) && user_home(to) => {
                let same = if from.starts_with("/home/") {
                    from == to
                } else {
                    from.to_lowercase() == to.to_lowercase()
                };
                (!same).then(|| Rebase::new(from, to, same_kind))
            }
            _ => None,
        };
        Ok(Self { main, home })
    }

    pub fn fields(&self, value: &mut Value) {
        self.main.fields(value);
        if let Some(home) = &self.home {
            home.fields(value);
        }
    }

    pub fn text(&self, value: &str) -> String {
        let moved = self.main.text(value);
        self.home
            .as_ref()
            .map_or_else(|| moved.clone(), |home| home.text(&moved))
    }

    /// `message`: its attachment fields, and the paths in attachment tags that stand alone in its text.
    pub fn message(&self, value: &mut Value) -> Result<(), BackupError> {
        let Value::Object(map) = value else {
            return Ok(());
        };
        for field in ["attachments", "images", "fileAttachments", "file", "card"] {
            if let Some(item) = map.get_mut(field) {
                self.fields(item);
            }
        }
        if let Some(Value::String(text)) = map.get_mut("text") {
            for rebase in std::iter::once(&self.main).chain(self.home.iter()) {
                *text = rebase.tags(text)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tag_inside_html_that_blank_lines_do_not_end_stays_as_pinned_node_leaves_it() {
        let paths = RestorePaths::new("/from/data", "/to/data").unwrap();
        let tag = r#"<attached-image path="/from/data/a.png" />"#;
        let moved = r#"<attached-image path="/to/data/a.png" />"#;
        for (before, after, moves) in [
            ("<pre>", "</pre>", false),
            ("  <STYLE a>", "</script>", false),
            ("<!-- x", "-->", false),
            ("<?php", "?>", false),
            ("<!DOCTYPE", ">", false),
            ("<![CDATA[", "]]>", false),
            ("<pre>x</pre>", "y", true),
            ("<!-- x -->", "y", true),
            ("<preset>", "y", true),
            ("<div>", "</div>", true),
            ("    <pre>", "y", true),
        ] {
            let text = |tag: &str| format!("{before}\n\n{tag}\n\n{after}\n\n{moved}");
            assert_eq!(
                paths.main.tags(&text(tag)).unwrap(),
                text(if moves { moved } else { tag }),
                "{before}"
            );
        }
    }
}
