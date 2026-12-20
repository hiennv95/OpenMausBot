use std::cmp::Ordering;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::clock::date_at;
use super::js::{json_string, trim, utf16_len, utf16_prefix};
use super::text;
use super::{PromptBot, PromptError, PromptWorkspace};

const MAX_LINES: usize = 200;
const MAX_BYTES: usize = 24_000;
const HEAD_BYTES: usize = 2_048;
const INDEX_MAX_TOPICS: usize = 40;
const INDEX_MAX_CHARS: usize = 2_000;
const ARCHIVE: &str = "archive.md";

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("memory pattern")
}

static TOPIC_NAME: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[\p{L}\p{N}_][\p{L}\p{N}_ .-]{0,199}\.md$"));
static LEAD: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:\s*\r?\n|#{1,6}[ \t]+[^\r\n]*\r?\n)*"));
static HEADING: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^#{1,6}[ \t]+([^\r\n]+)"));
static FRONT: LazyLock<Regex> = LazyLock::new(|| re(r"^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)"));
static FIELD: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(title|description|aliases|tags)\s*:\s*([^\n\r\u{2028}\u{2029}]*)$"));
static DASH_ITEM: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*-\s+"));
static ESCAPED: LazyLock<Regex> = LazyLock::new(|| re(r#"\\(["\\])"#));
static SPACES: LazyLock<Regex> = LazyLock::new(|| re(r"\s+"));
static DATED: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(- (\d{4}-\d{2}-\d{2}) · (?:from [^·\n]* · )?)(.*)$"));
static UNTIL_MARK: LazyLock<Regex> = LazyLock::new(|| re(r" · until (\d{4}-\d{2}-\d{2})(?: · |$)"));

#[derive(Default)]
struct Header {
    title: Option<String>,
    description: Option<String>,
    aliases: Vec<String>,
}

fn unquote(value: &str) -> String {
    let v = trim(value);
    let chars: Vec<char> = v.chars().collect();
    if chars.len() >= 2 && chars[0] == '"' && chars[chars.len() - 1] == '"' {
        if let Ok(serde_json::Value::String(parsed)) = serde_json::from_str(v) {
            return trim(&parsed).to_owned();
        }
        let inner: String = chars[1..chars.len() - 1].iter().collect();
        return trim(&ESCAPED.replace_all(&inner, "$1")).to_owned();
    }
    if chars.len() >= 2 && chars[0] == '\'' && chars[chars.len() - 1] == '\'' {
        let inner: String = chars[1..chars.len() - 1].iter().collect();
        return trim(&inner.replace("''", "'")).to_owned();
    }
    v.to_owned()
}

fn lines_of(text: &str) -> Vec<&str> {
    text.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

fn parse_header(text: &str) -> Header {
    let mut header = Header::default();
    let lead = LEAD.find(text).map_or("", |found| found.as_str());
    let heading = HEADING
        .captures(lead)
        .map(|found| trim(&found[1]).to_owned());
    let Some(front) = FRONT.captures(&text[lead.len()..]) else {
        header.title = heading.map(|title| utf16_prefix(&title, 160));
        return header;
    };
    let lines = lines_of(&front[1]);
    let mut at = 0;
    while at < lines.len() {
        let Some(field) = FIELD.captures(lines[at]) else {
            at += 1;
            continue;
        };
        let (key, value) = (&field[1], &field[2]);
        if key == "title" || key == "description" {
            let parsed = if trim(value).is_empty() {
                String::new()
            } else {
                utf16_prefix(&unquote(value), 160)
            };
            let slot = if key == "title" {
                &mut header.title
            } else {
                &mut header.description
            };
            *slot = (!parsed.is_empty()).then_some(parsed);
            at += 1;
            continue;
        }
        let mut items: Vec<String> = Vec::new();
        let bare = trim(value);
        if bare.starts_with('[') {
            let inner = bare.strip_prefix('[').unwrap_or(bare);
            let inner = inner.strip_suffix(']').unwrap_or(inner);
            items.extend(inner.split(',').map(str::to_owned));
        } else if !bare.is_empty() {
            items.extend(value.split(',').map(str::to_owned));
        } else {
            while at + 1 < lines.len() && DASH_ITEM.is_match(lines[at + 1]) {
                at += 1;
                items.push(DASH_ITEM.replace(lines[at], "").into_owned());
            }
        }
        for item in items
            .iter()
            .map(|item| unquote(item))
            .filter(|item| !item.is_empty())
        {
            if !header.aliases.contains(&item) {
                header.aliases.push(utf16_prefix(&item, 40));
            }
        }
        at += 1;
    }
    header.aliases.truncate(12);
    if header.title.is_none() {
        header.title = heading.map(|title| utf16_prefix(&title, 160));
    }
    header
}

fn read_head(path: &Path) -> String {
    let Ok(file) = fs::File::open(path) else {
        return String::new();
    };
    let mut buffer = Vec::with_capacity(HEAD_BYTES);
    if file
        .take(HEAD_BYTES as u64)
        .read_to_end(&mut buffer)
        .is_err()
    {
        return String::new();
    }
    String::from_utf8_lossy(&buffer).into_owned()
}

fn collation_key(name: &str) -> (Vec<(u8, char)>, Vec<bool>) {
    let primary = name
        .chars()
        .map(|ch| match ch {
            ' ' => (0, ch),
            '_' => (1, ch),
            '-' => (2, ch),
            '.' => (3, ch),
            '0'..='9' => (4, ch),
            _ => (5, ch.to_ascii_lowercase()),
        })
        .collect();
    (
        primary,
        name.chars().map(|ch| ch.is_ascii_uppercase()).collect(),
    )
}

fn locale_compare(a: &str, b: &str) -> Ordering {
    collation_key(a).cmp(&collation_key(b))
}

fn topic_names(dir: &Path) -> Result<Vec<String>, PromptError> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(Vec::new());
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !TOPIC_NAME.is_match(&name) || !fs::metadata(entry.path()).is_ok_and(|m| m.is_file()) {
            continue;
        }
        if !name.is_ascii() {
            return Err(PromptError::Unsupported("memory topic names beyond ASCII"));
        }
        names.push(name);
    }
    names.sort_by(|a, b| locale_compare(a, b));
    Ok(names)
}

fn topic_index(dir: &Path) -> Result<String, PromptError> {
    let mut names = topic_names(dir)?;
    names.sort_by_key(|name| name == ARCHIVE);
    if names.is_empty() {
        return Ok(String::new());
    }
    let mut lines: Vec<String> = Vec::new();
    let mut length = 0;
    let mut omitted = 0;
    for name in &names {
        if lines.len() >= INDEX_MAX_TOPICS {
            omitted += 1;
            continue;
        }
        let header = parse_header(&read_head(&dir.join(name)));
        let about = if name == ARCHIVE {
            "older notes moved out of MEMORY.md, kept for the record".to_owned()
        } else {
            [header.title.as_deref(), header.description.as_deref()]
                .into_iter()
                .flatten()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" — ")
        };
        let also = if header.aliases.is_empty() {
            String::new()
        } else {
            format!(" (also: {})", header.aliases.join(", "))
        };
        let about = if about.is_empty() {
            String::new()
        } else {
            format!(" — {about}")
        };
        let line = SPACES
            .replace_all(&format!("- memory/{name}{about}{also}"), " ")
            .into_owned();
        if length + utf16_len(&line) + 1 > INDEX_MAX_CHARS {
            omitted += 1;
            continue;
        }
        length += utf16_len(&line) + 1;
        lines.push(line);
    }
    if omitted > 0 {
        lines.push(format!("- …and {omitted} more in memory/"));
    }
    Ok(lines.join("\n"))
}

fn line_count(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.strip_suffix('\n').unwrap_or(text).split('\n').count()
    }
}

/// With no turn clock the zone is unknown, so only a date at least a day clear of today's UTC date is decided.
fn expired(until: &str, today: Option<&str>) -> Result<bool, PromptError> {
    if let Some(today) = today {
        return Ok(until < today);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64);
    let day = 86_400_000;
    if until < date_at(now - day, 0).as_str() {
        Ok(true)
    } else if until >= date_at(now + day, 0).as_str() {
        Ok(false)
    } else {
        Err(PromptError::Unsupported(
            "memory expiry within a day of today",
        ))
    }
}

fn without_expired(raw: &str, today: Option<&str>) -> Result<String, PromptError> {
    let lines = lines_of(raw);
    let mut dropped = vec![false; lines.len()];
    let mut at = 0;
    while at < lines.len() {
        let Some(entry) = DATED.captures(lines[at]) else {
            at += 1;
            continue;
        };
        let mut open = lines[at].matches("```").count() % 2 == 1;
        let mut end = at + 1;
        let mut next = at + 1;
        while next < lines.len() && !DATED.is_match(lines[next]) {
            let continued = lines[next].starts_with([' ', '\t']);
            if !open && !continued && !lines[next].starts_with("```") {
                break;
            }
            if lines[next].matches("```").count() % 2 == 1 {
                open = !open;
            }
            if !open {
                end = next + 1;
            }
            next += 1;
        }
        let rest = &entry[3];
        if !rest.starts_with("~~") {
            if let Some(until) = UNTIL_MARK.captures(rest) {
                if expired(&until[1], today)? {
                    dropped[at..end].iter_mut().for_each(|line| *line = true);
                }
            }
        }
        at = end;
    }
    if !dropped.contains(&true) {
        return Ok(raw.to_owned());
    }
    Ok(raw
        .split('\n')
        .enumerate()
        .filter(|(index, _)| !dropped[*index])
        .map(|(_, line)| line)
        .collect::<Vec<_>>()
        .join("\n"))
}

fn load(dir: &Path, today: Option<&str>) -> Result<Option<(String, String)>, PromptError> {
    let Ok(bytes) = fs::read(dir.join("MEMORY.md")) else {
        return Ok(None);
    };
    let raw = String::from_utf8_lossy(&bytes).into_owned();
    if trim(&raw).is_empty() || text::MEMORY_SEEDS.contains(&raw.as_str()) {
        return Ok(None);
    }
    let mut shown = without_expired(&raw, today)?;
    let mut truncated = false;
    if line_count(&shown) > MAX_LINES {
        shown = shown
            .split('\n')
            .take(MAX_LINES)
            .collect::<Vec<_>>()
            .join("\n");
        truncated = true;
    }
    if shown.len() > MAX_BYTES {
        let mut cut = MAX_BYTES;
        while !shown.is_char_boundary(cut) {
            cut -= 1;
        }
        shown.truncate(cut);
        shown = shown.trim_end_matches('\u{FFFD}').to_owned();
        truncated = true;
    }
    let note = if truncated {
        format!(
            " [MEMORY.md is {} lines and {} bytes; only the first {MAX_LINES} lines / {MAX_BYTES} bytes are shown above.]",
            line_count(&raw),
            raw.len()
        )
    } else {
        String::new()
    };
    Ok(Some((shown, note)))
}

pub(super) fn notes(
    ws: &PromptWorkspace,
    bot: &PromptBot,
    today: Option<&str>,
) -> Result<String, PromptError> {
    if !bot.memory_enabled {
        return Ok(String::new());
    }
    let workspace = ws.workspace_dir(&bot.id);
    let folder = workspace.join("memory");
    if fs::read_dir(folder.join("threads")).is_ok_and(|mut entries| entries.next().is_some()) {
        return Err(PromptError::Unsupported("thread notes"));
    }
    let index = topic_index(&folder)?;
    let index = if index.is_empty() {
        index
    } else {
        let root = workspace
            .to_str()
            .ok_or(PromptError::Unsupported("a non-UTF-8 path"))?;
        format!(
            "\n\nYour topic notes (not loaded; paths are relative to {}, not your working folder; when a request touches one of these topics, read that file with your file tools before you answer):\n{index}",
            json_string(root)
        )
    };
    Ok(match load(&workspace, today)? {
        None => index,
        Some((shown, note)) => format!("\n\nYour memory (MEMORY.md):\n{shown}{note}{index}"),
    })
}
