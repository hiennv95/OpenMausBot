//! `GET /api/internal/session-search` and `session-read` of pinned Node (`routes/internal-session-history.ts`): an agent
//! reads its own earlier conversations. What this backend does not hold is refused in words, never answered short.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::js_data::{is_whitespace, number, trim};

pub const READ_MAX_UNITS: usize = 8_000;

/// Why the source did not answer.
pub enum Refusal {
    Forbidden(&'static str),
    Unsupported(String),
    Unavailable(&'static str),
}

pub struct Room {
    pub name: String,
    pub tasks: Vec<(String, Option<String>)>,
}

pub struct Scope {
    pub memory_enabled: bool,
    pub in_room: bool,
    /// Threads the asker may recall from: its own, its tasks and the rooms that feed it.
    pub own_threads: Vec<String>,
    pub rooms: BTreeMap<String, Room>,
    pub tasks: BTreeMap<String, String>,
}

/// Rooms the asker is in: `(id, name, member names)` it can post into, and `(name, reason)` it cannot.
#[derive(Default)]
pub struct RoomList {
    pub rooms: Vec<(String, String, Vec<String>)>,
    pub unpostable: Vec<(String, String)>,
}

#[derive(Clone, Copy, Default)]
pub struct Range {
    pub since: Option<i64>,
    pub until: Option<i64>,
}

pub struct Hit {
    pub thread_id: String,
    pub message_id: String,
    pub at: i64,
    pub role: String,
    pub digest: bool,
    pub snippet: String,
    pub from: Option<String>,
    pub peer: Option<String>,
}

pub struct Message {
    pub at: i64,
    pub role: String,
    pub text: String,
    pub from: Option<String>,
    pub peer: Option<String>,
}

/// The conversations behind the two routes.
pub trait HistorySource: Send + Sync {
    fn rooms(&self, bot_id: &str, thread_id: &str) -> Result<RoomList, Refusal>;
    fn scope(&self, bot_id: &str, thread_id: &str) -> Result<Scope, Refusal>;
    fn recall(
        &self,
        fts: &str,
        threads: &[String],
        limit: usize,
        range: Range,
    ) -> Result<Vec<Hit>, Refusal>;
    fn recent(&self, threads: &[String], range: Range, limit: usize) -> Result<Vec<Hit>, Refusal>;
    fn read(&self, thread_id: &str, message_id: &str) -> Result<Option<Message>, Refusal>;
    /// `{ file, at, snippet }` hits in the memory files the asker may search, at most `limit`.
    fn memory_recall(
        &self,
        _bot_id: &str,
        _thread_id: &str,
        _fts: &str,
        _limit: usize,
    ) -> Result<Vec<Value>, Refusal> {
        Err(Refusal::Unsupported("searching memory files".into()))
    }
    /// The accepted team notes the asker's department may search: empty while the team has none.
    fn team_hits(&self, _bot_id: &str) -> Result<Vec<Value>, Refusal> {
        Err(Refusal::Unsupported("searching team memory".into()))
    }
}

pub type Reply = (u16, Value);

fn failed(status: u16, error: impl Into<String>) -> Reply {
    (status, json!({ "error": error.into() }))
}

fn refused(refusal: Refusal) -> Reply {
    match refusal {
        Refusal::Forbidden(error) => failed(403, error),
        Refusal::Unsupported(what) => failed(
            501,
            format!("{what} is not ported to the Rust backend, so this call was not answered"),
        ),
        Refusal::Unavailable(error) => failed(503, error),
    }
}

fn param<'a>(query: &'a [(String, String)], key: &str) -> Option<&'a str> {
    query
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

const DISCLOSURE: &str = "a call from inside a room that reads the bot's private conversations, which must be shown to the room as a line the Rust backend cannot write yet";

pub fn search(
    source: &dyn HistorySource,
    thread_id: &str,
    query: &[(String, String)],
    now: i64,
) -> Reply {
    let from_bot = param(query, "fromBotId").unwrap_or_default();
    let scope = match source.scope(from_bot, thread_id) {
        Ok(scope) => scope,
        Err(refusal) => return refused(refusal),
    };
    let q = trim(param(query, "q").unwrap_or_default());
    if param(query, "scope") == Some("threads") {
        return refused(Refusal::Unsupported(
            "the list of the bot's other conversations".into(),
        ));
    }
    let since_raw = param(query, "since").filter(|raw| !raw.is_empty());
    let until_raw = param(query, "until").filter(|raw| !raw.is_empty());
    let parse = |raw: Option<&str>, parser: fn(&str, i64) -> Result<Option<i64>, String>| match raw
    {
        Some(raw) => parser(raw, now),
        None => Ok(None),
    };
    let (since, until) = match (parse(since_raw, parse_since), parse(until_raw, parse_until)) {
        (Ok(since), Ok(until)) => (since, until),
        (Err(what), _) | (_, Err(what)) => {
            return refused(Refusal::Unsupported(what));
        }
    };
    if since_raw.is_some() && since.is_none() {
        return failed(
            400,
            "since must be a date, or a span like 24h, 3d, today, yesterday",
        );
    }
    if until_raw.is_some() && until.is_none() {
        return failed(
            400,
            "until must be a date, or a span like 24h, 3d, today, yesterday",
        );
    }
    if q.contains('\0') {
        return failed(400, "q cannot contain a NUL character");
    }
    if q.is_empty() && since.is_none() {
        return failed(400, "q or since is required");
    }
    let range = Range { since, until };
    let limit = number(param(query, "limit").unwrap_or("0"));
    let limit = if limit.is_finite() && limit > 0.0 {
        limit.trunc().min(25.0) as usize
    } else {
        12
    };
    let scope_name = param(query, "scope").unwrap_or("all");
    if !["all", "conversations", "memory", "team"].contains(&scope_name) {
        return failed(400, "scope must be all, conversations, memory, or team");
    }
    if scope_name == "team" && !scope.memory_enabled {
        return (
            200,
            json!({ "hits": [], "memoryHits": [], "teamHits": [], "teamMemoryDisabled": true }),
        );
    }
    let memory_hits =
        if matches!(scope_name, "all" | "memory") && !q.is_empty() && scope.memory_enabled {
            match fts_query(q) {
                None => Vec::new(),
                Some(fts) => match source.memory_recall(from_bot, thread_id, &fts, limit) {
                    Ok(hits) => hits.into_iter().take(limit).collect(),
                    Err(refusal) => return refused(refusal),
                },
            }
        } else {
            Vec::new()
        };
    let team_hits = if matches!(scope_name, "all" | "team") && scope.memory_enabled {
        match source.team_hits(from_bot) {
            Ok(hits) => hits,
            Err(refusal) => return refused(refusal),
        }
    } else {
        Vec::new()
    };
    if matches!(scope_name, "memory" | "team") {
        return (
            200,
            json!({ "hits": [], "memoryHits": memory_hits, "teamHits": team_hits }),
        );
    }
    let found = if q.is_empty() {
        source.recent(&scope.own_threads, range, limit)
    } else {
        match fts_query(q) {
            Some(fts) => source.recall(&fts, &scope.own_threads, limit, range),
            None => Ok(Vec::new()),
        }
    };
    let found = match found {
        Ok(found) => found,
        Err(refusal) => return refused(refusal),
    };
    let mut hits = Vec::with_capacity(found.len());
    let mut crossed_any = false;
    for hit in found {
        let room = scope.rooms.get(&hit.thread_id);
        let task = match room {
            Some(room) => room
                .tasks
                .iter()
                .find(|(id, _)| *id == hit.thread_id)
                .and_then(|(_, title)| title.clone()),
            None => scope.tasks.get(&hit.thread_id).cloned(),
        };
        let crossed = scope.in_room && room.is_none() && hit.thread_id != thread_id;
        crossed_any |= crossed;
        let mut row = Map::new();
        row.insert("threadId".into(), hit.thread_id.clone().into());
        row.insert("messageId".into(), hit.message_id.into());
        row.insert("at".into(), hit.at.into());
        row.insert("role".into(), hit.role.into());
        if hit.digest {
            row.insert("kind".into(), "digest".into());
        }
        row.insert("snippet".into(), hit.snippet.into());
        if let Some(from) = hit.from {
            row.insert("from".into(), from.into());
        }
        if let Some(peer) = hit.peer {
            row.insert("peer".into(), peer.into());
        }
        if let Some(task) = task {
            row.insert("task".into(), task.into());
        }
        if let Some(room) = room {
            row.insert("room".into(), room.name.clone().into());
        }
        row.insert("current".into(), (hit.thread_id == thread_id).into());
        row.insert("crossed".into(), crossed.into());
        hits.push(Value::Object(row));
    }
    if crossed_any {
        return refused(Refusal::Unsupported(DISCLOSURE.into()));
    }
    (
        200,
        json!({ "hits": hits, "memoryHits": memory_hits, "teamHits": team_hits }),
    )
}

/// `GET /api/internal/rooms`: at most 50 of each, as Node lists them.
pub fn rooms(source: &dyn HistorySource, bot_id: &str, thread_id: &str) -> Reply {
    match source.rooms(bot_id, thread_id) {
        Ok(list) => {
            let rooms: Vec<Value> = list
                .rooms
                .into_iter()
                .take(50)
                .map(|(id, name, members)| json!({ "id": id, "name": name, "members": members }))
                .collect();
            let unpostable: Vec<Value> = list
                .unpostable
                .into_iter()
                .take(50)
                .map(|(name, reason)| json!({ "name": name, "reason": reason }))
                .collect();
            (200, json!({ "rooms": rooms, "unpostable": unpostable }))
        }
        Err(refusal) => refused(refusal),
    }
}

pub fn read(source: &dyn HistorySource, thread_id: &str, query: &[(String, String)]) -> Reply {
    let scope = match source.scope(param(query, "fromBotId").unwrap_or_default(), thread_id) {
        Ok(scope) => scope,
        Err(refusal) => return refused(refusal),
    };
    let wanted = trim(param(query, "threadId").unwrap_or_default());
    let message_id = trim(param(query, "messageId").unwrap_or_default());
    if wanted.is_empty() || message_id.is_empty() {
        return failed(400, "threadId and messageId are required");
    }
    let message = if scope.own_threads.iter().any(|own| own == wanted) {
        match source.read(wanted, message_id) {
            Ok(message) => message,
            Err(refusal) => return refused(refusal),
        }
    } else {
        None
    };
    let Some(message) = message else {
        return failed(404, "no such message in your conversations");
    };
    let crossed = scope.in_room && wanted != thread_id && !scope.rooms.contains_key(wanted);
    if crossed {
        return refused(Refusal::Unsupported(DISCLOSURE.into()));
    }
    let units: Vec<u16> = message.text.encode_utf16().collect();
    let text = if units.len() > READ_MAX_UNITS {
        format!("{}…", String::from_utf16_lossy(&units[..READ_MAX_UNITS]))
    } else {
        message.text
    };
    let mut row = Map::new();
    row.insert("threadId".into(), wanted.into());
    row.insert("messageId".into(), message_id.into());
    row.insert("at".into(), message.at.into());
    row.insert("role".into(), message.role.into());
    row.insert("text".into(), text.into());
    if let Some(from) = message.from {
        row.insert("from".into(), from.into());
    }
    if let Some(peer) = message.peer {
        row.insert("peer".into(), peer.into());
    }
    row.insert("crossed".into(), false.into());
    if let Some(task) = scope.tasks.get(wanted) {
        row.insert("task".into(), task.clone().into());
    }
    (200, Value::Object(row))
}

const STOP_WORDS: &str = "a an and are as at be by did do for from had has have how i in is it its of on or that the this to was we were what when where which who why with you your";

static CJK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}ーｰﾞﾟ]$")
        .expect("CJK character class")
});
static WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\p{L}\p{N}]$").expect("word character class"));

/// `ftsPhrase`: a quoted phrase whose tokens line up with the indexed form, CJK characters one to a token.
fn fts_phrase(term: &str) -> String {
    let mut out = String::from('"');
    let (mut left_cjk, mut left_word) = (false, false);
    for ch in term.chars().filter(|ch| *ch != '"') {
        let mut buf = [0; 4];
        let current = ch.encode_utf8(&mut buf);
        let (cjk, word) = (CJK.is_match(current), WORD.is_match(current));
        if (left_cjk && word) || (left_word && cjk) {
            out.push(' ');
        }
        out.push(ch);
        left_cjk = cjk;
        left_word = word;
    }
    out.push('"');
    out
}

/// `ftsQuery(query, "all")`: every content word as a quoted phrase, so `AND`, `NOT`, `*` and `:` are searched, not parsed.
pub fn fts_query(query: &str) -> Option<String> {
    let tokens: Vec<String> = query
        .split(is_whitespace)
        .map(|token| trim(&token.replace('"', "")).to_owned())
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.is_empty() {
        return None;
    }
    let stops: Vec<&str> = STOP_WORDS.split(' ').collect();
    let content: Vec<&String> = tokens
        .iter()
        .filter(|token| !stops.contains(&token.to_lowercase().as_str()))
        .collect();
    let chosen: Vec<&String> = if content.is_empty() {
        tokens.iter().collect()
    } else {
        content
    };
    Some(
        chosen
            .into_iter()
            .map(|token| fts_phrase(token))
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// `[...] snippet` as `recallMessages` reads it: marks removed, runs of whitespace one space, ends trimmed.
pub fn tidy_snippet(snippet: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for ch in snippet.replace('\u{200b}', "").chars() {
        if is_whitespace(ch) {
            gap = true;
        } else {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.push(ch);
        }
    }
    out
}

/// `peerProvenanceAuthor`: the bot a message opens by naming as its sender.
pub fn peer_author(text: &str) -> Option<String> {
    let named = |prefix: &str, suffix: &str| {
        let rest = text.strip_prefix(prefix)?;
        for (seen, (at, ch)) in rest.char_indices().enumerate() {
            if seen > 0 && rest[at..].starts_with(suffix) {
                return Some(rest[..at].to_owned());
            }
            if matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
                return None;
            }
        }
        None
    };
    named(
        "[Message from @",
        ", another bot in this OpenMausBot workspace",
    )
    .or_else(|| named("[From @", " (bot) · message · "))
}

static SPAN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([0-9]{1,4})\s*([hdw])$").expect("span"));
static DAY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}$").expect("day"));
static EPOCH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]{12,}$").expect("epoch"));
static STAMP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([0-9]{4}-[0-9]{2}-[0-9]{2})T([0-9]{2}:[0-9]{2})(:[0-9]{2})?(\.[0-9]{1,9})?(Z|[+-][0-9]{2}:[0-9]{2})?$")
        .expect("stamp")
});

fn local_datetime(ms: i64) -> Result<jiff::civil::DateTime, String> {
    let at = jiff::Timestamp::from_millisecond(ms).map_err(|error| error.to_string())?;
    Ok(jiff::tz::TimeZone::system().to_datetime(at))
}

/// A local time as `new Date(y, m, d, h, ...)` reads it when the zone skips or repeats it.
fn local_millis(zone: &jiff::tz::TimeZone, at: jiff::civil::DateTime) -> Result<i64, String> {
    let stamp = zone
        .to_ambiguous_timestamp(at)
        .compatible()
        .map_err(|error| error.to_string())?;
    Ok(stamp.as_millisecond())
}

fn local_midnight(now: i64, days_back: i64) -> Result<i64, String> {
    let mut day = local_datetime(now)?.date();
    for _ in 0..days_back {
        day = day.yesterday().map_err(|error| error.to_string())?;
    }
    local_millis(&jiff::tz::TimeZone::system(), day.at(0, 0, 0, 0))
}

/// `parseSince`. `Err` names a form pinned Node reads that this backend does not.
pub fn parse_since(value: &str, now: i64) -> Result<Option<i64>, String> {
    let text = trim(value).to_lowercase();
    if text.is_empty() {
        return Ok(None);
    }
    if let Some(span) = SPAN.captures(&text) {
        let unit: i64 = match &span[2] {
            "h" => 3_600_000,
            "d" => 86_400_000,
            _ => 7 * 86_400_000,
        };
        return Ok(Some(now - span[1].parse::<i64>().unwrap_or(0) * unit));
    }
    if text == "today" || text == "yesterday" {
        return local_midnight(now, i64::from(text == "yesterday")).map(Some);
    }
    if EPOCH.is_match(&text) {
        return Ok(text.parse::<i64>().ok());
    }
    if !text.bytes().any(|byte| byte.is_ascii_digit()) {
        return Ok(None);
    }
    let original = trim(value);
    if DAY.is_match(&text) {
        let Ok(date) = text.parse::<jiff::civil::Date>() else {
            return Ok(None);
        };
        return local_millis(&jiff::tz::TimeZone::system(), date.at(0, 0, 0, 0)).map(Some);
    }
    if let Some(parts) = STAMP.captures(original) {
        let civil = format!(
            "{}T{}{}",
            &parts[1],
            &parts[2],
            parts.get(3).map_or(":00", |m| m.as_str())
        );
        let Ok(civil) = civil.parse::<jiff::civil::DateTime>() else {
            return Ok(None);
        };
        let millis = parts.get(4).map_or(0, |m| {
            let digits = &m.as_str()[1..];
            format!("{digits:0<3}")[..3].parse::<i64>().unwrap_or(0)
        });
        let zone = match parts.get(5).map(|m| m.as_str()) {
            None => jiff::tz::TimeZone::system(),
            Some("Z") => jiff::tz::TimeZone::UTC,
            Some(offset) => {
                let sign = if offset.starts_with('-') { -1 } else { 1 };
                let hours: i8 = offset[1..3].parse().unwrap_or(0);
                let minutes: i8 = offset[4..6].parse().unwrap_or(0);
                match jiff::tz::Offset::from_seconds(
                    sign * (i32::from(hours) * 3600 + i32::from(minutes) * 60),
                ) {
                    Ok(offset) => offset.to_time_zone(),
                    Err(_) => return Ok(None),
                }
            }
        };
        return local_millis(&zone, civil).map(|at| Some(at + millis));
    }
    Err("a since or until written other than as a span, today, yesterday, a day (YYYY-MM-DD), a millisecond time or an ISO date and time".into())
}

/// `parseUntil`: a form that names a day means its last instant.
pub fn parse_until(value: &str, now: i64) -> Result<Option<i64>, String> {
    let at = parse_since(value, now)?;
    let text = trim(value).to_lowercase();
    match at {
        Some(at) if text == "today" || text == "yesterday" || DAY.is_match(&text) => {
            let end = local_datetime(at)?.date().at(23, 59, 59, 999_000_000);
            local_millis(&jiff::tz::TimeZone::system(), end).map(Some)
        }
        other => Ok(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_is_every_content_word_as_a_quoted_phrase() {
        assert_eq!(
            fts_query("  the Pricing  AND \"audit\" *  ").as_deref(),
            Some(r#""Pricing" "audit" "*""#)
        );
        assert_eq!(fts_query("the of").as_deref(), Some(r#""the" "of""#));
        assert_eq!(fts_query("   "), None);
        assert_eq!(fts_query("猫のabc").as_deref(), Some(r#""猫 の abc""#));
    }

    #[test]
    fn a_snippet_loses_its_marks_and_extra_space() {
        assert_eq!(tidy_snippet("\u{200b} a \n\t b\u{200b}c  "), "a bc");
    }

    #[test]
    fn a_peer_is_named_by_the_opening_of_its_message() {
        assert_eq!(
            peer_author("[Message from @Ann, another bot in this OpenMausBot workspace] hi")
                .as_deref(),
            Some("Ann")
        );
        assert_eq!(
            peer_author("[From @Bo (bot) · message · x").as_deref(),
            Some("Bo")
        );
        assert_eq!(
            peer_author("[Message from @, another bot in this OpenMausBot workspace]"),
            None
        );
        assert_eq!(
            peer_author("[Message from @A\nB, another bot in this OpenMausBot workspace]"),
            None
        );
        assert_eq!(peer_author("hello"), None);
    }

    #[test]
    fn spans_and_epoch_times_read_as_pinned_node_reads_them() {
        assert_eq!(
            parse_since("24h", 100_000_000),
            Ok(Some(100_000_000 - 86_400_000))
        );
        assert_eq!(
            parse_since("2 W", 1_000_000_000),
            Ok(Some(1_000_000_000 - 14 * 86_400_000))
        );
        assert_eq!(parse_since("   ", 0), Ok(None));
        assert_eq!(parse_since("1700000000000", 0), Ok(Some(1_700_000_000_000)));
        assert_eq!(parse_since("last tuesday", 0), Ok(None));
        assert!(parse_since("last 2 tuesdays", 0).is_err());
        for text in ["٣d", "٢٠٢٦-٠١-٠١", "2026-01-01T10:00+٠١:٠٠"] {
            assert_ne!(parse_since(text, 0).map(|at| at.is_some()), Ok(true));
        }
    }
}
