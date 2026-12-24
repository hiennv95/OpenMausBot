//! `GET` and `POST /api/cloud-send/memory`: a move's memory (what bots noted, what they learned about the person, and each
//! team's shared context). Pinned Node: server/cloud-send-memory.ts.
//!
//! Team context and team memory are Team Cloud's: a read or a merge that would reach them is refused whole by the caller.

use crate::js_data;
use crate::memory::store::{MEMORY_INDEX, MemoryFiles, hash_text};
use crate::memory::update::{fact_identity, is_memory_seed, parse_entries};
use regex::Regex;
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::LazyLock;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

pub const BODY_MAX: usize = 16 * 1024 * 1024;
pub const JOURNAL_ROWS: usize = 500;

fn id(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

pub fn bot_id(text: &str) -> bool {
    id(text)
}

/// A string as zod's `max` counts it: in UTF-16 code units.
fn longest(value: Option<&Value>, most: usize) -> Option<&str> {
    value?
        .as_str()
        .filter(|text| text.encode_utf16().count() <= most)
}

fn list(value: &Value, most: usize) -> Option<&Vec<Value>> {
    value.as_array().filter(|list| list.len() <= most)
}

pub struct About {
    pub learned: Vec<Value>,
    pub removed: Vec<String>,
}

pub struct Merge {
    pub bot: Option<String>,
    pub files: Vec<(String, String)>,
    pub journal: Vec<Value>,
    pub about: Option<About>,
    /// Whether it carries any team, which is Team Cloud's.
    pub teams: bool,
}

fn learned_fact(value: &Value) -> Option<Value> {
    let fact = value.as_object()?;
    let mut kept = serde_json::Map::new();
    for (name, most) in [
        ("id", 100),
        ("text", 400),
        ("line", 600),
        ("botId", 128),
        ("botName", 200),
    ] {
        longest(fact.get(name), most)?;
        kept.insert(name.into(), fact[name].clone());
    }
    let at = fact.get("at").filter(|at| at.is_number())?;
    kept.insert("at".into(), at.clone());
    Some(Value::Object(kept))
}

/// `{ v: 1, bot?, files?, journal?, about?, teams? }` as Node's schema reads it; None where it refuses the body.
pub fn merge_asked(body: &Value) -> Option<Merge> {
    let object = body.as_object()?;
    (object.get("v").and_then(Value::as_f64) == Some(1.0)).then_some(())?;
    let bot = match object.get("bot") {
        None => None,
        Some(bot) => Some(bot.as_str().filter(|bot| id(bot))?.to_owned()),
    };
    let mut files = Vec::new();
    if let Some(sent) = object.get("files") {
        for file in list(sent, 2_000)? {
            let file = file.as_object()?;
            let path = longest(file.get("path"), 300)?;
            let text = longest(file.get("text"), 512 * 1024)?;
            files.push((path.to_owned(), text.to_owned()));
        }
    }
    let mut rows = Vec::new();
    if let Some(sent) = object.get("journal") {
        let sent = list(sent, JOURNAL_ROWS)?;
        sent.iter().all(Value::is_object).then_some(())?;
        rows = sent.clone();
    }
    let about = match object.get("about") {
        None => None,
        Some(about) => {
            let about = about.as_object()?;
            let learned = list(about.get("learned")?, 500)?
                .iter()
                .map(learned_fact)
                .collect::<Option<Vec<_>>>()?;
            let removed = list(about.get("removed")?, 1_000)?
                .iter()
                .map(|one| longest(Some(one), 400).map(str::to_owned))
                .collect::<Option<Vec<_>>>()?;
            Some(About { learned, removed })
        }
    };
    let mut teams = false;
    if let Some(sent) = object.get("teams") {
        let sent = list(sent, 200)?;
        for team in sent {
            let team = team.as_object()?;
            longest(team.get("section"), 60)?;
            match team.get("context")? {
                Value::Null => {}
                context => {
                    longest(Some(context), 24_000)?;
                }
            }
            list(team.get("memory")?, 2_000)?;
        }
        teams = !sent.is_empty();
    }
    Some(Merge {
        bot,
        files,
        journal: rows,
        about,
        teams,
    })
}

const FRONT_OPEN: &str = "---\n";
const FRONT_CLOSE: &str = "\n---\n";

/// The front matter a note opens with, closing line included: `^---\n[\s\S]*?\n---\n`.
fn front(text: &str) -> &str {
    if !text.starts_with(FRONT_OPEN) {
        return "";
    }
    match text[FRONT_OPEN.len()..].find(FRONT_CLOSE) {
        Some(at) => &text[..FRONT_OPEN.len() + at + FRONT_CLOSE.len()],
        None => "",
    }
}

/// One piece of a memory file as a merge compares it: a dated entry with the lines it runs over, or any other line.
fn blocks(text: &str) -> Vec<(String, String)> {
    let lines: Vec<&str> = text.split('\n').collect();
    let entries: HashMap<usize, _> = parse_entries(text)
        .into_iter()
        .map(|entry| (entry.line, entry))
        .collect();
    let mut out = Vec::new();
    let mut line = 0;
    while line < lines.len() {
        if let Some(entry) = entries.get(&line) {
            out.push((
                lines[entry.line..entry.end].join("\n"),
                format!("e:{}", fact_identity(&entry.body)),
            ));
            line = entry.end;
            continue;
        }
        if !js_data::trim(lines[line]).is_empty() {
            out.push((
                lines[line].to_owned(),
                format!("l:{}", fact_identity(&lines[line].replace("~~", ""))),
            ));
        }
        line += 1;
    }
    out
}

/// The identities of a memory file's pieces, in short hashes: what a move's check compares.
pub fn memory_lines(text: &str) -> Vec<String> {
    let body = &text[front(text).len()..];
    let mut seen = HashSet::new();
    blocks(body)
        .into_iter()
        .map(|(_, identity)| hash_text(&identity)[..12].to_owned())
        .filter(|short| seen.insert(short.clone()))
        .collect()
}

/// `mergeMemoryText(theirs, mine)`: this server's file with each piece of the incoming one it lacks added after its own,
/// in order. The same fact, however it was dated or marked since, counts once. A file this server lacks arrives as it is.
pub fn merge_memory_text(here: &str, incoming: &str) -> String {
    if js_data::trim(here).is_empty() {
        return incoming.to_owned();
    }
    let head = front(incoming);
    let mut known: HashSet<String> = blocks(&here[front(here).len()..])
        .into_iter()
        .map(|(_, identity)| identity)
        .collect();
    let mut adding = Vec::new();
    for (text, identity) in blocks(&incoming[head.len()..]) {
        if known.insert(identity) {
            adding.push(text);
        }
    }
    let base = if front(here).is_empty() && !head.is_empty() {
        format!("{head}{here}")
    } else {
        here.to_owned()
    };
    if adding.is_empty() {
        return base;
    }
    static TAIL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]*$")
            .expect("tail")
    });
    format!("{}\n{}\n", TAIL.replace(&base, ""), adding.join("\n"))
}

fn text_of(path: &std::path::Path) -> io::Result<Option<String>> {
    match std::fs::read(path) {
        Ok(bytes) => String::from_utf8(bytes).map(Some).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "a memory file that is not UTF-8",
            )
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// `readMemoryFile(bot).text`: the index, followed through a link, unless it is blank or only the text a bot starts with. A file
/// that cannot be read is no text. An error is only a file that is not UTF-8, which Node would read with replacements.
pub fn index_text(files: &MemoryFiles, bot: &str) -> io::Result<String> {
    let path = files.workspace_dir(bot).join(MEMORY_INDEX);
    match text_of(&path) {
        Ok(Some(text)) if !js_data::trim(&text).is_empty() && !is_memory_seed(&text) => Ok(text),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => Err(error),
        _ => Ok(String::new()),
    }
}

/// `localeCompare` for file names under ICU's root collation: accents weigh after letters, capitals after lower case.
fn collate(a: &str, b: &str) -> Ordering {
    let primary = |text: &str| -> Vec<(bool, char)> {
        text.nfd()
            .filter(|ch| !is_combining_mark(*ch))
            .map(|ch| {
                (
                    !ch.is_alphanumeric(),
                    ch.to_lowercase().next().unwrap_or(ch),
                )
            })
            .collect()
    };
    let accents =
        |text: &str| -> Vec<char> { text.nfd().filter(|ch| is_combining_mark(*ch)).collect() };
    let case = |text: &str| -> Vec<bool> { text.chars().map(char::is_uppercase).collect() };
    primary(a)
        .cmp(&primary(b))
        .then_with(|| accents(a).cmp(&accents(b)))
        .then_with(|| case(a).cmp(&case(b)))
}

/// `memoryFiles`: a bot's index unless it holds nothing, then each topic and log with words in it, newest first.
pub fn memory_files(files: &MemoryFiles, bot: &str) -> io::Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    let index = index_text(files, bot)?;
    if !js_data::trim(&index).is_empty() {
        out.push((MEMORY_INDEX.to_owned(), index));
    }
    let Ok(overview) = files.overview(bot) else {
        return Ok(out);
    };
    for group in ["topics", "logs"] {
        let mut listed: Vec<&Value> = overview[group].as_array().into_iter().flatten().collect();
        listed.sort_by(|a, b| {
            b["modifiedAt"]
                .as_i64()
                .cmp(&a["modifiedAt"].as_i64())
                .then_with(|| {
                    collate(
                        a["name"].as_str().unwrap_or_default(),
                        b["name"].as_str().unwrap_or_default(),
                    )
                })
        });
        for file in listed {
            let path = file["path"].as_str().unwrap_or_default();
            let absolute = files
                .resolve(bot, path)
                .map_err(|error| io::Error::other(error.message))?;
            if let Some(text) = text_of(&absolute)?
                && !js_data::trim(&text).is_empty()
            {
                out.push((path.to_owned(), text));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_merge_is_read_as_the_schema_reads_it() {
        assert!(merge_asked(&json!({"v": 1})).unwrap().files.is_empty());
        let merge =
            merge_asked(&json!({"v": 1, "bot": "a", "files": [{"path": "p", "text": "t"}]}))
                .unwrap();
        assert_eq!(merge.files, [("p".to_owned(), "t".to_owned())]);
        assert!(merge_asked(&json!({"v": 1, "about": {"learned": [], "removed": []}, "teams": [], "files": [], "journal": []})).is_some_and(|merge| !merge.teams));
        for refused in [
            json!({"v": 2}),
            json!({"v": 1, "bot": "a b"}),
            json!({"v": 1, "files": [{"path": "p"}]}),
            json!({"v": 1, "journal": [1]}),
            json!({"v": 1, "about": {"learned": []}}),
            json!({"v": 1, "teams": [{"section": "s", "memory": []}]}),
            json!({"v": 1, "teams": [{"section": "s", "context": null}]}),
            json!({"v": 1, "files": [{"path": "😀".repeat(151), "text": ""}]}),
            json!([]),
        ] {
            assert!(merge_asked(&refused).is_none(), "{refused}");
        }
        assert!(
            merge_asked(&json!({"v": 1, "files": [{"path": "😀".repeat(150), "text": ""}]}))
                .is_some()
        );
        assert!(
            merge_asked(
                &json!({"v": 1, "teams": [{"section": "s", "context": null, "memory": []}]})
            )
            .unwrap()
            .teams
        );
    }

    #[test]
    fn a_learned_fact_keeps_the_fields_the_schema_names_in_its_order() {
        let merge = merge_asked(&json!({"v": 1, "about": {"learned": [
            {"extra": 1, "at": 2, "botName": "n", "botId": "b", "line": "l", "text": "t", "id": "i"}], "removed": []}})).unwrap();
        let keys: Vec<_> = merge.about.unwrap().learned[0]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys, ["id", "text", "line", "botId", "botName", "at"]);
    }

    #[test]
    fn a_note_is_merged_with_the_pieces_it_lacks_added_after_its_own() {
        let here = "# Notes\n- 2026-11-02 · from chat · Likes tea\n";
        let incoming = "# Notes\n- 2026-11-05 · Likes tea.\n- 2026-11-06 · Has a dog\n  and a cat\nloose line\n";
        assert_eq!(
            merge_memory_text(here, incoming),
            "# Notes\n- 2026-11-02 · from chat · Likes tea\n- 2026-11-06 · Has a dog\n  and a cat\nloose line\n"
        );
        assert_eq!(merge_memory_text("  \n", incoming), incoming);
        assert_eq!(merge_memory_text(here, here), here);
        assert_eq!(
            merge_memory_text("a\n", "---\ntitle: T\n---\na\n"),
            "---\ntitle: T\n---\na\n"
        );
    }

    #[test]
    fn a_front_matter_closes_on_the_first_line_of_three_dashes() {
        assert_eq!(front("---\nt: 1\n---\nbody\n---\n"), "---\nt: 1\n---\n");
        assert_eq!(front("---\n---\nbody"), "");
        assert_eq!(front("---\n\n---\nx"), "---\n\n---\n");
        assert_eq!(front("x\n---\n"), "");
    }

    #[test]
    fn the_same_fact_is_one_piece_whatever_its_marks() {
        let one = memory_lines(
            "- 2026-11-02 · from chat · Likes tea\n- 2026-11-03 · Likes tea.\nplain\nplain\n",
        );
        assert_eq!(one.len(), 2);
        assert!(one.iter().all(|short| short.len() == 12));
    }
}
