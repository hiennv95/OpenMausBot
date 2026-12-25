//! `memory_update` from a bot's turn: pinned Node's `editMemoryText` and `updateMemory` (`server/workspace.ts`), the entry
//! grammar of `server/memory-entries.ts`, conversation notes (`server/thread-notes.ts`) and forgetting
//! (`server/memory-forget.ts`).
//!
//! Security: a conversation's notes never reach the bot-wide memory by themselves; they are not journaled or archived.

use std::fs;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;

use super::store::{
    Failure, MEMORY_INDEX, MEMORY_MAX_BYTES, MEMORY_MAX_LINES, MemoryFiles, is_topic_name,
    thread_notes_path, write_atomic,
};
use crate::data::js_len;
use crate::template_privacy::redact_credentials;

pub const MEMORY_ENTRY_MAX_CHARS: usize = 1_000;
pub const MEMORY_ENTRY_MAX_LINES: usize = 20;
pub const ARCHIVE_TOPIC: &str = "archive.md";
const THREAD_NOTES_MAX_LINES: usize = 100;
const THREAD_NOTES_MAX_BYTES: usize = 12_000;
const SEP: &str = " · ";
pub const MEMORY_MATCH_CONFLICT: &str = "oldText must match exactly once in the latest memory (supersede also looks in memory/archive.md; replace and remove change MEMORY.md only). Re-read MEMORY.md and retry with a current, unique passage.";

const MEMORY_SEEDS: [&str; 5] = [
    "# Memory\n\nDurable notes this bot keeps between tasks. The first 200 lines\nload at the start of every session — keep this file short and curated.\nLonger notes belong in memory/<topic>.md files, read on demand.\n",
    "# Memória\n\nNotas permanentes que este bot mantém entre tarefas. As primeiras 200 linhas\nsão carregadas no início de cada sessão — mantenha este arquivo curto e organizado.\nNotas mais longas ficam em memory/<tópico>.md e são lidas quando necessário.\n",
    "# Memoria\n\nNotas permanentes que este bot mantiene entre tareas. Las primeras 200 líneas\nse cargan al inicio de cada sesión — mantén este archivo corto y organizado.\nLas notas más largas van en memory/<tema>.md y se leen cuando es necesario.\n",
    "# 메모리\n\n이 봇이 작업 사이에 계속 보관하는 메모예요. 처음 200줄은\n세션을 시작할 때마다 불러와요 — 이 파일은 짧고 잘 정리된 상태로 유지하세요.\n더 긴 메모는 memory/<주제>.md 파일에 두고, 필요할 때 읽어요.\n",
    "# 記憶\n\n這個機器人在不同任務之間保留的長期筆記。前 200 行\n會在每次工作階段開始時載入 — 請讓這個檔案保持簡短、整理好。\n較長的筆記放在 memory/<主題>.md 檔案裡，需要時再讀取。\n",
];

macro_rules! pattern {
    ($text:expr) => {{
        static PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new($text).expect("pattern"));
        &*PATTERN
    }};
}

fn dated() -> &'static Regex {
    pattern!(r"^(- (\d{4}-\d{2}-\d{2}) · (?:from [^·\n]* · )?)(.*)$")
}

fn trailing_marks() -> &'static Regex {
    pattern!(r"(?: · (?:updated|confirmed|until|expired|superseded|moved) \d{4}-\d{2}-\d{2})+$")
}

pub fn is_memory_seed(text: &str) -> bool {
    MEMORY_SEEDS.contains(&text)
}

/// `memoryLineCount`.
pub fn memory_line_count(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.strip_suffix('\n').unwrap_or(text).split('\n').count()
    }
}

pub fn memory_over_budget(text: &str) -> bool {
    memory_line_count(text) > MEMORY_MAX_LINES || text.len() > MEMORY_MAX_BYTES
}

fn thread_notes_over_budget(text: &str) -> bool {
    let lines = if text.is_empty() {
        0
    } else {
        text.split('\n').count()
    };
    lines > THREAD_NOTES_MAX_LINES || text.len() > THREAD_NOTES_MAX_BYTES
}

/// `isMemoryDate`: a real calendar day.
pub fn is_memory_date(value: &Value) -> bool {
    let Some(text) = value.as_str() else {
        return false;
    };
    pattern!(r"^\d{4}-\d{2}-\d{2}$").is_match(text) && text.parse::<jiff::civil::Date>().is_ok()
}

fn always_core(body: &str) -> bool {
    pattern!(r"(?i)(?-u:\b)(?:allerg[A-Za-z0-9_]*|anaphyla[A-Za-z0-9_]*|intoleran[A-Za-z0-9_]*|vegetarian|vegan|halal|kosher|gluten|lactose|diet[A-Za-z0-9_]*|diabet[A-Za-z0-9_]*|asthma[A-Za-z0-9_]*|epilep[A-Za-z0-9_]*|pregnan[A-Za-z0-9_]*|medicat[A-Za-z0-9_]*|medicine|medical|disabilit[A-Za-z0-9_]*|wheelchair|blind|deaf|health)(?-u:\b)")
        .is_match(body)
}

/// One dated entry of a notes file and the lines under it.
#[derive(Debug, Clone)]
pub struct Entry {
    pub line: usize,
    pub end: usize,
    pub raw: String,
    pub prefix: String,
    pub body: String,
    pub date: String,
    pub until: Option<String>,
    pub struck: bool,
}

fn until_mark(rest: &str) -> Option<String> {
    let mark = pattern!(r" · until (\d{4}-\d{2}-\d{2})");
    mark.captures_iter(rest)
        .find(|found| {
            let after = &rest[found.get(0).expect("whole match").end()..];
            after.is_empty() || after.starts_with(SEP)
        })
        .map(|found| found[1].to_owned())
}

fn toggles_fence(line: &str) -> bool {
    line.matches("```").count() % 2 == 1
}

/// `parseMemoryEntries`: undated hand-written lines are not entries.
pub fn parse_entries(text: &str) -> Vec<Entry> {
    let lines: Vec<&str> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    let mut out = Vec::new();
    let mut line = 0;
    while line < lines.len() {
        let raw = lines[line];
        let Some(found) = dated().captures(raw) else {
            line += 1;
            continue;
        };
        let mut open = toggles_fence(raw);
        let mut end = line + 1;
        let mut next = line + 1;
        while next < lines.len() && !dated().is_match(lines[next]) {
            let following = lines[next];
            if !open && !following.starts_with([' ', '\t']) && !following.starts_with("```") {
                break;
            }
            if toggles_fence(following) {
                open = !open;
            }
            if !open {
                end = next + 1;
            }
            next += 1;
        }
        let rest = &found[3];
        let struck = rest.starts_with("~~");
        let body = trailing_marks().replace(rest, "").into_owned();
        let body = body.strip_prefix("~~").unwrap_or(&body);
        let body = body.strip_suffix("~~").unwrap_or(body).trim().to_owned();
        out.push(Entry {
            line,
            end,
            raw: raw.to_owned(),
            prefix: found[1].to_owned(),
            body,
            date: found[2].to_owned(),
            until: until_mark(rest),
            struck,
        });
        line = end;
    }
    out
}

pub(super) fn is_expired(entry: &Entry, today: &str) -> bool {
    !entry.struck && entry.until.as_deref().is_some_and(|until| until < today)
}

fn is_retired(entry: &Entry) -> bool {
    let after_until = pattern!(
        r" · until \d{4}-\d{2}-\d{2}(?: · (?:updated|confirmed) \d{4}-\d{2}-\d{2})* · expired \d{4}-\d{2}-\d{2}(?: · |$)"
    );
    after_until.is_match(&entry.raw)
        || trailing_marks()
            .find(&entry.raw)
            .is_some_and(|marks| pattern!(r" · expired \d{4}-\d{2}-\d{2}").is_match(marks.as_str()))
}

pub(super) fn dropping_lines(text: &str, dropped: &std::collections::HashSet<usize>) -> String {
    text.split('\n')
        .enumerate()
        .filter(|(index, _)| !dropped.contains(index))
        .map(|(_, line)| line)
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn without_expired(text: &str, today: &str) -> String {
    let dropped: std::collections::HashSet<usize> = parse_entries(text)
        .iter()
        .filter(|entry| is_expired(entry, today))
        .flat_map(|entry| entry.line..entry.end)
        .collect();
    if dropped.is_empty() {
        text.to_owned()
    } else {
        dropping_lines(text, &dropped)
    }
}

pub(crate) fn without_superseded(text: &str) -> String {
    let dropped = parse_entries(text)
        .iter()
        .filter(|entry| entry.struck)
        .flat_map(|entry| entry.line..entry.end)
        .collect();
    dropping_lines(text, &dropped)
}

fn undated_lines(text: &str) -> Vec<String> {
    let in_entry: std::collections::HashSet<usize> = parse_entries(text)
        .iter()
        .flat_map(|entry| entry.line..entry.end)
        .collect();
    text.split('\n')
        .enumerate()
        .map(|(index, line)| (index, line.strip_suffix('\r').unwrap_or(line).trim()))
        .filter(|(index, line)| {
            !line.is_empty() && !in_entry.contains(index) && !line.starts_with('#')
        })
        .map(|(_, line)| line.to_owned())
        .collect()
}

/// `foldForMatch`.
pub fn fold_for_match(text: &str) -> String {
    let folded: String = text
        .nfkc()
        .collect::<String>()
        .to_lowercase()
        .replace(['‘', '’', 'ʼ'], "'")
        .replace(['“', '”'], "\"");
    pattern!(r"\s+").replace_all(&folded, " ").trim().to_owned()
}

/// `passageMatcher`: whole words of the passage, however the note was typed; `None` for under three letters.
pub fn passage_matcher(passage: &str) -> Option<impl Fn(&str) -> bool> {
    let folded = fold_for_match(passage);
    if folded.chars().filter(|ch| ch.is_alphanumeric()).count() < 3 {
        return None;
    }
    Some(move |text: &str| {
        let haystack = fold_for_match(text);
        let word = |ch: Option<char>| ch.is_some_and(char::is_alphanumeric);
        haystack.char_indices().any(|(at, _)| {
            haystack[at..].starts_with(&folded)
                && !word(haystack[..at].chars().next_back())
                && !word(haystack[at + folded.len()..].chars().next())
        })
    })
}

/// `factIdentity`.
pub fn fact_identity(text: &str) -> String {
    let normal: String = text.nfc().collect();
    let bare = pattern!(r"^\s*(?:[-*•]|\d+[.)])\s+").replace(&normal, "");
    let spaced = pattern!(r"\s+").replace_all(&bare, " ");
    let trimmed = spaced.trim();
    trimmed
        .strip_suffix('.')
        .unwrap_or(trimmed)
        .trim()
        .to_owned()
}

fn clean_source(source: &str) -> String {
    let replaced = source.replace('·', "-");
    let collapsed = pattern!(r"\s+").replace_all(&replaced, " ");
    crate::data::js_slice(collapsed.trim(), 80)
}

fn normalise_entry_text(text: &str) -> String {
    let trimmed = pattern!(r"^(?:[-*•]|\d+[.)])\s+")
        .replace(text.trim(), "")
        .into_owned();
    if trimmed.contains("```") {
        return trimmed.replace('\n', "\n  ");
    }
    pattern!(r"[ \t]+")
        .replace_all(&pattern!(r"\s*\n\s*").replace_all(&trimmed, " "), " ")
        .into_owned()
}

/// One memory_update as the bot sent it: a field the bot left out is `None`.
#[derive(Debug, Clone, Default)]
pub struct Update {
    pub action: Option<Value>,
    pub text: Option<Value>,
    pub old_text: Option<Value>,
    pub until: Option<Value>,
}

impl Update {
    pub fn from_body(body: &Value) -> Self {
        let field = |key: &str| body.get(key).cloned();
        Self {
            action: field("action"),
            text: field("text"),
            old_text: field("oldText"),
            until: field("until"),
        }
    }

    fn action(&self) -> &str {
        self.action.as_ref().and_then(Value::as_str).unwrap_or("")
    }

    fn text(&self) -> Option<&str> {
        self.text.as_ref().and_then(Value::as_str)
    }

    fn old_text(&self) -> Option<&str> {
        self.old_text.as_ref().and_then(Value::as_str)
    }

    fn until(&self) -> Option<&str> {
        self.until.as_ref().and_then(Value::as_str)
    }
}

fn refusal(code: &str, error: &str) -> Value {
    json!({ "ok": false, "code": code, "error": error })
}

/// `memoryUpdateProblem`.
fn update_problem(update: &Update) -> Option<Value> {
    let action = update.action();
    let needs_text = action != "remove";
    let needs_old = action != "append";
    let filled = |value: Option<&str>| value.is_some_and(|text| !text.trim().is_empty());
    if !["append", "replace", "remove", "supersede"].contains(&action)
        || (needs_text && !filled(update.text()))
        || (!needs_text && update.text.is_some())
        || (needs_old && !filled(update.old_text()))
        || (!needs_old && update.old_text.is_some())
    {
        return Some(refusal(
            "invalid",
            "Use append with text, replace or supersede with text and oldText, or remove with oldText.",
        ));
    }
    if let Some(text) = update.text() {
        let lines = text.split('\n').count();
        if js_len(text) > MEMORY_ENTRY_MAX_CHARS || lines > MEMORY_ENTRY_MAX_LINES {
            return Some(refusal(
                "invalid",
                &format!(
                    "text is {} characters over {lines} lines; keep it to one fact of at most {MEMORY_ENTRY_MAX_CHARS} characters and {MEMORY_ENTRY_MAX_LINES} lines.",
                    js_len(text)
                ),
            ));
        }
    }
    if let Some(until) = &update.until
        && (!is_memory_date(until) || (action != "append" && action != "supersede"))
    {
        return Some(refusal(
            "invalid",
            "until is a YYYY-MM-DD date, the last day the fact holds, and goes with append or supersede.",
        ));
    }
    None
}

/// The day, as `memoryDate` reads the local clock, and where the save came from.
pub struct Stamp<'a> {
    pub today: &'a str,
    pub source: &'a str,
}

fn memory_entry(text: &str, stamp: &Stamp<'_>, until: Option<&str>) -> String {
    let source = clean_source(stamp.source);
    let from = if source.is_empty() {
        String::new()
    } else {
        format!("from {source}{SEP}")
    };
    let body = pattern!(r" · until \d{4}-\d{2}-\d{2}$")
        .replace(&normalise_entry_text(text), "")
        .into_owned();
    let mark = until.map_or_else(String::new, |until| format!("{SEP}until {until}"));
    format!("- {}{SEP}{from}{body}{mark}", stamp.today)
}

fn append_entry(base: &str, entry: &str) -> String {
    let gap = if !base.is_empty() && !base.ends_with('\n') {
        "\n"
    } else {
        ""
    };
    format!("{base}{gap}{entry}\n")
}

fn line_span(text: &str, index: usize, length: usize) -> (usize, usize) {
    let start = if index == 0 {
        usize::from(text.starts_with('\n'))
    } else {
        text[..index].rfind('\n').map_or(0, |at| at + 1)
    };
    let end = text[index + length..]
        .find('\n')
        .map_or(text.len(), |at| index + length + at);
    (start, end)
}

fn parse_entry(line: &str) -> Option<(String, String)> {
    dated()
        .captures(line)
        .map(|found| (found[1].to_owned(), found[3].to_owned()))
}

/// What one memory_update makes of a notes file: `Ok((next, entry))`, or the refusal.
pub fn edit_memory_text(
    current: &str,
    update: &Update,
    stamp: &Stamp<'_>,
) -> Result<(String, Option<String>), Value> {
    if let Some(problem) = update_problem(update) {
        return Err(problem);
    }
    let until = update.until();
    let text = update.text().map(|text| redact_credentials(text, &[]));
    let today = stamp.today;
    if update.action() == "append" {
        let entry = memory_entry(text.as_deref().unwrap_or(""), stamp, until);
        return Ok((append_entry(current, &entry), Some(entry)));
    }
    let old_text = update.old_text().unwrap_or("");
    let index = match current.find(old_text) {
        Some(index)
            if {
                let after = index + current[index..].chars().next().map_or(1, char::len_utf8);
                current[after..].find(old_text).is_none()
            } =>
        {
            index
        }
        _ => return Err(refusal("conflict", MEMORY_MATCH_CONFLICT)),
    };
    let (start, end) = line_span(current, index, old_text.len());
    let line = &current[start..end];
    let parsed = if old_text.contains('\n') {
        None
    } else {
        parse_entry(line)
    };
    let replace_line =
        |replacement: &str| format!("{}{replacement}{}", &current[..start], &current[end..]);
    let cut = index - start;
    let left = parsed.as_ref().and_then(|_| {
        parse_entry(&format!(
            "{}{}",
            &line[..cut],
            &line[cut + old_text.len()..]
        ))
    });
    let entry_marks =
        pattern!(r" · (?:updated|confirmed|until|expired|superseded|moved) \d{4}-\d{2}-\d{2}");
    match update.action() {
        "remove" => {
            if let Some((_, body)) = &left
                && entry_marks
                    .replace_all(body, "")
                    .replace("~~", "")
                    .trim()
                    .is_empty()
            {
                let after = if current[end..].starts_with('\n') {
                    end + 1
                } else {
                    end
                };
                return Ok((format!("{}{}", &current[..start], &current[after..]), None));
            }
            let mut next = format!(
                "{}{}",
                &current[..index],
                &current[index + old_text.len()..]
            );
            let (rest_start, rest_end) = line_span(&next, index, 0);
            let at_line_start = index == 0 || next[..index].ends_with('\n');
            if pattern!(r"^\s*(?:[-*•]|\d+[.)])\s*$").is_match(&next[rest_start..rest_end]) {
                let after = if next[rest_end..].starts_with('\n') {
                    rest_end + 1
                } else {
                    rest_end
                };
                next = format!("{}{}", &next[..rest_start], &next[after..]);
            } else if at_line_start && next[index..].starts_with('\n') {
                next = format!("{}{}", &next[..index], &next[index + 1..]);
            }
            Ok((next, None))
        }
        "supersede" => {
            if old_text.contains('\n') {
                return Err(refusal(
                    "invalid",
                    "supersede works on one entry line at a time; give oldText from a single entry.",
                ));
            }
            let body = match &parsed {
                Some((_, body)) => body.clone(),
                None => pattern!(r"^(?:[-*•]|\d+[.)])\s+")
                    .replace(line, "")
                    .into_owned(),
            };
            if body.starts_with("~~") {
                return Err(refusal(
                    "conflict",
                    "That entry is already struck through. Replace or remove it, or append the new fact on its own.",
                ));
            }
            let lead = match &parsed {
                Some((prefix, _)) => prefix.clone(),
                None if line == body => String::new(),
                None => "- ".to_owned(),
            };
            let struck = format!("{lead}~~{body}~~{SEP}superseded {today}");
            let entry = memory_entry(text.as_deref().unwrap_or(""), stamp, until);
            Ok((append_entry(&replace_line(&struck), &entry), Some(entry)))
        }
        _ => {
            let text = text.unwrap_or_default();
            let Some((prefix, _)) = parsed else {
                return Ok((
                    format!(
                        "{}{text}{}",
                        &current[..index],
                        &current[index + old_text.len()..]
                    ),
                    None,
                ));
            };
            let typed =
                pattern!(r"^\s*- \d{4}-\d{2}-\d{2} · (?:from [^·\n]* · )?").replace(&text, "");
            let swapped = format!("{}{typed}{}", &line[..cut], &line[cut + old_text.len()..]);
            let body = match parse_entry(&swapped) {
                Some((_, body)) => body,
                None => normalise_entry_text(&swapped),
            };
            let body = pattern!(r" · updated \d{4}-\d{2}-\d{2}$").replace(&body, "");
            let entry = format!("{prefix}{body}{SEP}updated {today}");
            Ok((replace_line(&entry), Some(entry)))
        }
    }
}

struct Room {
    text: String,
    moved: Vec<String>,
}

fn make_room(text: &str, today: &str, keep: Option<&str>) -> Room {
    if !memory_over_budget(text) {
        return Room {
            text: text.to_owned(),
            moved: Vec::new(),
        };
    }
    let all: Vec<&str> = text.split('\n').collect();
    let kept = keep
        .and_then(|keep| keep.split('\n').next())
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned());
    let group = |entry: &Entry| {
        if entry.struck {
            0
        } else if is_expired(entry, today) {
            1
        } else {
            2
        }
    };
    let mut entries: Vec<Entry> = parse_entries(text)
        .into_iter()
        .filter(|entry| {
            Some(&entry.raw) != kept.as_ref() && (group(entry) < 2 || !always_core(&entry.body))
        })
        .collect();
    entries.sort_by(|a, b| {
        group(a)
            .cmp(&group(b))
            .then_with(|| a.date.cmp(&b.date))
            .then(a.line.cmp(&b.line))
    });
    let order: Vec<(usize, usize, String)> = entries
        .iter()
        .map(|entry| (entry.line, entry.end, all[entry.line..entry.end].join("\n")))
        .collect();
    let size = |text: &str| text.len() + 1;
    let mut lines = memory_line_count(text) as i64;
    let mut bytes = text.len() as i64;
    let movable_lines: i64 = order.iter().map(|(line, end, _)| (end - line) as i64).sum();
    let movable_bytes: i64 = order.iter().map(|(_, _, text)| size(text) as i64).sum();
    if lines - movable_lines > MEMORY_MAX_LINES as i64
        || bytes - movable_bytes > MEMORY_MAX_BYTES as i64
    {
        return Room {
            text: text.to_owned(),
            moved: Vec::new(),
        };
    }
    let mut out: Vec<&(usize, usize, String)> = Vec::new();
    for item in &order {
        if lines <= MEMORY_MAX_LINES as i64 && bytes <= MEMORY_MAX_BYTES as i64 {
            break;
        }
        out.push(item);
        lines -= (item.1 - item.0) as i64;
        bytes -= size(&item.2) as i64;
    }
    let gone: std::collections::HashSet<usize> =
        out.iter().flat_map(|(line, end, _)| *line..*end).collect();
    out.sort_by_key(|(line, _, _)| *line);
    Room {
        text: dropping_lines(text, &gone),
        moved: out.into_iter().map(|(_, _, text)| text.clone()).collect(),
    }
}

struct Archived {
    entry: Entry,
    span: String,
}

impl MemoryFiles {
    pub(super) fn read_regular(&self, bot_id: &str, relative: &str) -> Option<String> {
        let path = self.workspace_dir(bot_id).join(relative);
        let meta = fs::symlink_metadata(&path).ok()?;
        if !meta.is_file() {
            return None;
        }
        fs::read_to_string(path).ok()
    }

    pub(super) fn write_topic(&self, bot_id: &str, name: &str, text: &str) -> Result<(), Failure> {
        self.ensure_workspace(bot_id)?;
        let path = self.workspace_dir(bot_id).join("memory").join(name);
        write_atomic(&path, &redact_credentials(text, &[]))?;
        Ok(())
    }

    fn archived_entry_named(&self, bot_id: &str, old_text: &str, today: &str) -> Option<Archived> {
        let text = self.read_regular(bot_id, &format!("memory/{ARCHIVE_TOPIC}"))?;
        let lines: Vec<&str> = text
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .collect();
        let wanted = old_text.replace("\r\n", "\n");
        let mut found = None;
        for entry in parse_entries(&text) {
            if entry.struck || is_expired(&entry, today) || is_retired(&entry) {
                continue;
            }
            let span = lines[entry.line..entry.end].join("\n");
            if !span.contains(&wanted) {
                continue;
            }
            if found.is_some() {
                return None;
            }
            found = Some(Archived { entry, span });
        }
        found
    }

    fn strike_archived(&self, bot_id: &str, archived: &Archived, today: &str) -> bool {
        let relative = format!("memory/{ARCHIVE_TOPIC}");
        let Some(text) = self.read_regular(bot_id, &relative) else {
            return false;
        };
        let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
        let plain: Vec<&str> = text
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .collect();
        let same: Vec<Entry> = parse_entries(&text)
            .into_iter()
            .filter(|entry| {
                !entry.struck && plain[entry.line..entry.end].join("\n") == archived.span
            })
            .collect();
        if same.len() != 1 {
            return false;
        }
        let at = same[0].line;
        let carriage = if lines[at].ends_with('\r') { "\r" } else { "" };
        lines[at] = format!(
            "{}~~{}~~{SEP}superseded {today}{carriage}",
            archived.entry.prefix, archived.entry.body
        );
        if self.read_regular(bot_id, &relative).as_deref() != Some(text.as_str()) {
            return false;
        }
        self.write_topic(bot_id, ARCHIVE_TOPIC, &lines.join("\n"))
            .is_ok()
    }

    pub(super) fn append_archive(&self, bot_id: &str, lines: &[String]) -> Result<(), Failure> {
        let path = self
            .workspace_dir(bot_id)
            .join("memory")
            .join(ARCHIVE_TOPIC);
        let head = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error.into()),
        };
        let gap = if !head.is_empty() && !head.ends_with('\n') {
            "\n"
        } else {
            ""
        };
        self.write_topic(
            bot_id,
            ARCHIVE_TOPIC,
            &format!("{head}{gap}{}\n", lines.join("\n")),
        )
    }

    /// `updateMemory`: one memory_update applied to MEMORY.md, moving the oldest entries to the archive when it fills.
    pub fn update_memory(
        &self,
        bot_id: &str,
        update: &Update,
        stamp: &Stamp<'_>,
    ) -> Result<Value, Failure> {
        if let Some(problem) = update_problem(update) {
            return Ok(problem);
        }
        let dir = self.ensure_workspace(bot_id)?;
        let raw = fs::read_to_string(dir.join(MEMORY_INDEX))?;
        let current = if is_memory_seed(&raw) {
            ""
        } else {
            raw.as_str()
        };
        let today = stamp.today;
        let old_text = update.old_text().unwrap_or("");
        let archived = (update.action() == "supersede"
            && !without_superseded(&without_expired(current, today)).contains(old_text))
        .then(|| self.archived_entry_named(bot_id, old_text, today))
        .flatten();
        let edited = match &archived {
            Some(_) => edit_memory_text(
                current,
                &Update {
                    action: Some(json!("append")),
                    text: update.text.clone(),
                    old_text: None,
                    until: update.until.clone(),
                },
                stamp,
            ),
            None => edit_memory_text(current, update, stamp),
        };
        let (next, entry) = match edited {
            Ok(edited) => edited,
            Err(refused) => return Ok(refused),
        };
        let room = make_room(&next, today, entry.as_deref());
        if !room.moved.is_empty() {
            let marked: Vec<String> = room
                .moved
                .iter()
                .map(|moved| match moved.split_once('\n') {
                    Some((first, rest)) => format!("{first}{SEP}moved {today}\n{rest}"),
                    None => format!("{moved}{SEP}moved {today}"),
                })
                .collect();
            self.append_archive(bot_id, &marked)?;
        }
        write_atomic(
            &dir.join(MEMORY_INDEX),
            &redact_credentials(&room.text, &[]),
        )?;
        let unstruck = archived
            .as_ref()
            .filter(|archived| !self.strike_archived(bot_id, archived, today))
            .map(|archived| archived.entry.raw.clone());
        let undated = if room.moved.is_empty() {
            Vec::new()
        } else {
            undated_lines(&redact_credentials(&room.text, &[]))
        };
        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.insert("truncated".into(), json!(memory_over_budget(&room.text)));
        if let Some(entry) = entry {
            out.insert("entry".into(), json!(entry));
        }
        out.insert("moved".into(), json!(room.moved));
        if !undated.is_empty() {
            out.insert("undated".into(), json!(undated));
        }
        if let Some(unstruck) = unstruck {
            out.insert("unstruck".into(), json!(unstruck));
        }
        Ok(Value::Object(out))
    }

    fn read_thread_notes(&self, bot_id: &str, thread_id: &str) -> Result<String, Failure> {
        match self.read_doc(bot_id, &thread_notes_path(thread_id)) {
            Ok(doc) => Ok(doc.text),
            Err(Failure::Store(_)) => Ok(String::new()),
            Err(error) => Err(error),
        }
    }

    /// `updateThreadNotes`: nothing moves out when the notes fill.
    pub fn update_thread_notes(
        &self,
        bot_id: &str,
        thread_id: &str,
        update: &Update,
        stamp: &Stamp<'_>,
    ) -> Result<Value, Failure> {
        let path = thread_notes_path(thread_id);
        let current = self.read_doc(bot_id, &path)?.text;
        let (next, entry) = match edit_memory_text(&current, update, stamp) {
            Ok(edited) => edited,
            Err(mut refused) => {
                let conflict = refused["code"] == "conflict"
                    && (update.action() != "supersede"
                        || refused["error"] == MEMORY_MATCH_CONFLICT);
                if conflict {
                    refused["error"] = json!(
                        "old_text must match exactly once in this conversation's notes. Re-read them and retry with a current, unique passage."
                    );
                }
                return Ok(refused);
            }
        };
        let written = self.write_doc(bot_id, &path, &next, None)?;
        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.insert("scope".into(), json!("thread"));
        out.insert(
            "truncated".into(),
            json!(thread_notes_over_budget(&written.after)),
        );
        if let Some(entry) = entry {
            out.insert("entry".into(), json!(entry));
        }
        out.insert("moved".into(), json!([]));
        Ok(Value::Object(out))
    }

    /// `forgetInNotes`: MEMORY.md first, then each topic note.
    pub(super) fn topic_names(&self, bot_id: &str) -> Vec<String> {
        let mut topics: Vec<String> = fs::read_dir(self.workspace_dir(bot_id).join("memory"))
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| is_topic_name(name))
                    .collect()
            })
            .unwrap_or_default();
        topics.sort();
        topics
    }

    fn forget_in_notes(
        &self,
        bot_id: &str,
        mentions: &dyn Fn(&str) -> bool,
    ) -> Result<Vec<String>, Failure> {
        let mut removed = Vec::new();
        if let Some(index) = self.read_regular(bot_id, MEMORY_INDEX)
            && !is_memory_seed(&index)
        {
            let (text, gone) = without_mentions(&index, mentions);
            if !gone.is_empty() {
                self.ensure_workspace(bot_id)?;
                write_atomic(
                    &self.workspace_dir(bot_id).join(MEMORY_INDEX),
                    &redact_credentials(&text, &[]),
                )?;
                removed.extend(gone);
            }
        }
        for topic in self.topic_names(bot_id) {
            let Some(text) = self.read_regular(bot_id, &format!("memory/{topic}")) else {
                continue;
            };
            let (text, gone) = without_mentions(&text, mentions);
            if gone.is_empty() {
                continue;
            }
            self.write_topic(bot_id, &topic, &text)?;
            removed.extend(gone);
        }
        Ok(removed)
    }

    fn forget_in_thread_notes(
        &self,
        bot_id: &str,
        thread_id: &str,
        mentions: &dyn Fn(&str) -> bool,
    ) -> Result<Vec<String>, Failure> {
        let current = self.read_thread_notes(bot_id, thread_id)?;
        if current.is_empty() {
            return Ok(Vec::new());
        }
        let (text, removed) = without_mentions(&current, mentions);
        if !removed.is_empty() {
            self.write_doc(bot_id, &thread_notes_path(thread_id), &text, None)?;
        }
        Ok(removed)
    }

    /// `clearForgotten`: what the person forgot before stops blocking a fact they asked to remember again.
    pub(super) fn clear_forgotten(&self, text: &str) -> Result<(), Failure> {
        let path = self.data_dir().join("profile-learned.json");
        let Ok(raw) = fs::read_to_string(&path) else {
            return Ok(());
        };
        let Ok(parsed) = crate::json_input::from_str::<Value>(&raw) else {
            return Ok(());
        };
        let strings = |key: &str| -> Vec<String> {
            parsed
                .get(key)
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        let forgotten = strings("forgotten");
        let kept: Vec<String> = forgotten
            .iter()
            .filter(|passage| !passage_matcher(passage).is_some_and(|matches| matches(text)))
            .cloned()
            .collect();
        if kept.len() == forgotten.len() {
            return Ok(());
        }
        let identity = fact_identity(text);
        let removed: Vec<String> = strings("removed")
            .into_iter()
            .filter(|kept| *kept != identity)
            .collect();
        let learned: Vec<Value> = parsed
            .get("learned")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter(|fact| {
                        ["id", "text", "line", "botId", "botName"]
                            .iter()
                            .all(|key| fact.get(key).is_some_and(Value::is_string))
                            && fact.get("at").is_some_and(Value::is_number)
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let file = json!({ "learned": learned, "removed": removed, "forgotten": kept });
        let text = serde_json::to_string_pretty(&file).unwrap_or_default();
        write_atomic(&path, &format!("{text}\n"))?;
        Ok(())
    }

    /// `botMemoryUpdate` without About me: `prefer` and forgetting from About me are refused by the caller.
    fn bot_memory_update(
        &self,
        bot_id: &str,
        update: &Update,
        stamp: &Stamp<'_>,
    ) -> Result<Value, Failure> {
        if update.action() == "forget" {
            let passage = update.old_text().unwrap_or("");
            let Some(mentions) = passage_matcher(passage) else {
                return Ok(refusal(
                    "invalid",
                    "forget needs old_text: a few words that name what to forget, at least three letters.",
                ));
            };
            let forgotten = self.forget_in_notes(bot_id, &mentions)?;
            return Ok(json!({ "ok": true, "forgotten": forgotten, "aboutMe": [] }));
        }
        let result = self.update_memory(bot_id, update, stamp)?;
        if matches!(update.action(), "append" | "supersede")
            && result["ok"] == true
            && let Some(text) = update.text()
        {
            self.clear_forgotten(text)?;
        }
        Ok(result)
    }

    /// `scopedMemoryUpdate`: `thread` when the conversation's saves default to its own notes.
    pub fn scoped_memory_update(
        &self,
        bot_id: &str,
        body: &Value,
        stamp: &Stamp<'_>,
        thread: Option<&str>,
    ) -> Result<Value, Failure> {
        let update = Update::from_body(body);
        let scope = body.get("scope").and_then(Value::as_str);
        let Some(thread) =
            thread.filter(|_| scope != Some("everywhere") && update.action() != "prefer")
        else {
            return self.bot_memory_update(bot_id, &update, stamp);
        };
        if update.action() == "forget" {
            let result = self.bot_memory_update(bot_id, &update, stamp)?;
            let Some(mentions) = update.old_text().and_then(passage_matcher) else {
                return Ok(result);
            };
            if result["ok"] != true {
                return Ok(result);
            }
            let mut forgotten = self.forget_in_thread_notes(bot_id, thread, &mentions)?;
            forgotten.extend(
                result["forgotten"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned),
            );
            let mut result = result;
            result["forgotten"] = json!(forgotten);
            return Ok(result);
        }
        let passage = update.old_text();
        if scope != Some("thread")
            && passage.is_some_and(|passage| !passage.trim().is_empty())
            && !self
                .read_thread_notes(bot_id, thread)?
                .contains(passage.unwrap_or(""))
        {
            return self.bot_memory_update(bot_id, &update, stamp);
        }
        let result = self.update_thread_notes(bot_id, thread, &update, stamp)?;
        if matches!(update.action(), "append" | "supersede")
            && result["ok"] == true
            && let Some(text) = update.text()
        {
            self.clear_forgotten(text)?;
        }
        Ok(result)
    }
}

/// `withoutMentions`: each note that mentions the passage goes; headings, blank lines and frontmatter stay.
fn without_mentions(text: &str, mentions: &dyn Fn(&str) -> bool) -> (String, Vec<String>) {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut drop = std::collections::HashSet::new();
    let mut entry_lines = std::collections::HashSet::new();
    let mut removed = Vec::new();
    for entry in parse_entries(text) {
        entry_lines.extend(entry.line..entry.end);
        let mut joined = vec![entry.body.clone()];
        joined.extend(
            lines[entry.line + 1..entry.end]
                .iter()
                .map(|line| (*line).to_owned()),
        );
        if !mentions(&joined.join("\n")) {
            continue;
        }
        drop.extend(entry.line..entry.end);
        removed.push(entry.body);
    }
    let mut frontmatter = lines.first().is_some_and(|line| line.trim() == "---");
    for (index, line) in lines.iter().enumerate() {
        if index > 0 && frontmatter && line.trim() == "---" {
            frontmatter = false;
            continue;
        }
        if frontmatter || entry_lines.contains(&index) || line.trim().starts_with('#') {
            continue;
        }
        let bare = pattern!(r"^\s*(?:[-*•]|\d+[.)])\s+")
            .replace(line, "")
            .replace("~~", "");
        let bare = bare.trim();
        if bare.is_empty() || !mentions(bare) {
            continue;
        }
        drop.insert(index);
        removed.push(bare.to_owned());
    }
    (dropping_lines(text, &drop), removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dated_entries_carry_their_marks() {
        let entries = parse_entries(
            "# Memory\n- 2026-01-02 · from chat · likes tea · until 2026-03-01\n- loose line\n",
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].body, "likes tea");
        assert_eq!(entries[0].until.as_deref(), Some("2026-03-01"));
    }

    #[test]
    fn a_passage_matches_whole_words_only() {
        let matches = passage_matcher("IST").unwrap();
        assert!(matches("meeting at 9 IST"));
        assert!(!matches("my dentist"));
        assert!(passage_matcher("ab").is_none());
    }
}
