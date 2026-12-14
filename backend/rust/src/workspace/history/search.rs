use super::{History, ReadSlots, active_leaf, open_reader};
use crate::workspace::{CompanionRead, FixtureRouter, workspace_reader};
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use omb_backend::workspace_lease::WorkspaceLease;
use rusqlite::functions::FunctionFlags;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, ErrorCode};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::Mutex as LeaseMutex;

const DEFAULT_LIMIT: f64 = 40.0;
const MAX_LIMIT: f64 = 100.0;
const SEARCH_DEADLINE: Duration = Duration::from_secs(30);
const PROGRESS_STEPS: i32 = 10_000;
const BEFORE_MATCH: usize = 60;
const AFTER_MATCH: usize = 90;
const ELLIPSIS: &str = "\u{2026}";

const SCAN: &str = "SELECT thread_id, id, at, role, kind, text, json_extract(json, '$.tool.name') AS tool_name, json_extract(json, '$.from.name') AS from_name FROM messages ";
const MATCHES: &str = "((kind = 'text' AND text IS NOT NULL AND omb_search_lower(text) LIKE ? ESCAPE '\\') \
       OR (kind = 'activity' AND tool_name IS NOT NULL AND omb_search_lower(tool_name) LIKE ? ESCAPE '\\')) \
    ORDER BY at DESC LIMIT ?";

enum Owner {
    Bot(Value),
    Group(Value),
}

struct ThreadOwner {
    owner: Owner,
    name: Option<Value>,
    title: Option<Value>,
}

#[derive(Default)]
pub(in crate::workspace) struct ThreadOwners(HashMap<String, ThreadOwner>);

impl ThreadOwners {
    pub(in crate::workspace) fn from_roster(bots: &[Value], groups: &[Value]) -> Self {
        let mut owners = HashMap::new();
        let mut add = |record: &Value, owner: fn(Value) -> Owner, titled: bool| {
            let tasks = record["tasks"].as_array().map(Vec::as_slice).unwrap_or(&[]);
            let threads = std::iter::once(&record["threadId"])
                .chain(tasks.iter().map(|task| &task["threadId"]));
            for thread in threads.filter_map(Value::as_str) {
                owners
                    .entry(thread.to_owned())
                    .or_insert_with(|| ThreadOwner {
                        owner: owner(record["id"].clone()),
                        name: record.get("name").cloned(),
                        title: tasks
                            .iter()
                            .find(|task| task["threadId"] == thread)
                            .filter(|_| titled)
                            .and_then(|task| task.get("title").cloned()),
                    });
            }
        };
        for bot in bots {
            add(bot, Owner::Bot, true);
        }
        for group in groups {
            add(group, Owner::Group, group["dm"] != true);
        }
        Self(owners)
    }

    pub(in crate::workspace) fn retitle(&mut self, bot: &str, thread: &str, title: &Value) {
        if let Some(owner) = self.0.get_mut(thread)
            && matches!(&owner.owner, Owner::Bot(id) if id == bot)
        {
            owner.title = Some(title.clone());
        }
    }
}

pub(in crate::workspace) type SharedOwners = Arc<RwLock<ThreadOwners>>;

#[derive(Clone)]
struct Search {
    app: FixtureRouter,
    history: Arc<History>,
    lease: Arc<LeaseMutex<WorkspaceLease>>,
    owners: SharedOwners,
    slots: ReadSlots,
}

pub(in crate::workspace) fn router(
    app: FixtureRouter,
    history: Arc<History>,
    lease: Arc<LeaseMutex<WorkspaceLease>>,
    owners: SharedOwners,
) -> Router {
    Router::new()
        .route("/api/search", get(search))
        .with_state(Search {
            app,
            history,
            lease,
            owners,
            slots: ReadSlots::new(1, 7),
        })
}

#[derive(Serialize)]
struct Hits {
    hits: Vec<Hit>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Hit {
    thread_id: String,
    message_id: String,
    at: Value,
    role: Value,
    kind: Value,
    snippet: String,
    match_start: usize,
    match_length: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bot_id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    group_id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    task: Option<Value>,
    on_active_path: bool,
}

struct Row {
    thread_id: String,
    message_id: String,
    at: Value,
    role: Value,
    kind: Value,
    haystack: String,
    from: Option<Value>,
}

fn unavailable(message: &'static str) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({ "error": message })),
    )
        .into_response()
}

async fn search(
    State(search): State<Search>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    companion: Option<Extension<CompanionRead>>,
) -> Response {
    let peer = match workspace_reader(&search.app, &headers, companion) {
        Ok(peer) => peer,
        Err(refusal) => return *refusal,
    };
    let first = |name: &str| {
        query.as_deref().and_then(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
        })
    };
    let needle = js_trim(&first("q").unwrap_or_default()).to_lowercase();
    let limit = first("limit")
        .filter(|raw| !raw.is_empty())
        .map_or(DEFAULT_LIMIT, |raw| clamp_limit(&raw));
    let thread = first("threadId")
        .map(|raw| js_trim(&raw).to_owned())
        .filter(|id| !id.is_empty());
    let visible = peer.visibility(
        &search
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock")
            .snapshot,
    );
    if thread.as_ref().is_some_and(|id| {
        !visible.thread(id)
            || !search
                .owners
                .read()
                .expect("search owners lock")
                .0
                .contains_key(id)
    }) {
        return super::error(StatusCode::NOT_FOUND, "no such conversation");
    }
    if needle.is_empty() {
        return Json(Hits { hits: Vec::new() }).into_response();
    }
    let Some(permit) = search.slots.acquire().await else {
        return unavailable("Search is busy. Try again shortly.");
    };
    let allowed = peer.member().then(|| {
        search
            .owners
            .read()
            .expect("search owners lock")
            .0
            .keys()
            .filter(|thread| visible.thread(thread))
            .cloned()
            .collect::<HashSet<_>>()
    });
    let outcome = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let _lease = search.lease;
        let deadline = Instant::now() + SEARCH_DEADLINE;
        let Some(db) = open_reader(&search.history.directory)? else {
            return Ok(Vec::new());
        };
        db.progress_handler(PROGRESS_STEPS, Some(move || Instant::now() >= deadline));
        hits(
            &db,
            &search.owners,
            &needle,
            limit,
            thread.as_deref(),
            allowed,
        )
    })
    .await;
    match outcome {
        Ok(Ok(mut hits)) => {
            if peer.companion() {
                hits.iter_mut()
                    .filter_map(|hit| hit.from.as_mut())
                    .for_each(crate::workspace::scrub);
            }
            let visible = peer.visibility(
                &search
                    .app
                    .workspace
                    .state
                    .lock()
                    .expect("workspace lock")
                    .snapshot,
            );
            hits.retain(|hit| visible.thread(&hit.thread_id));
            peer.response(Json(Hits { hits }).into_response())
        }
        Ok(Err(Failure::Interrupted)) => unavailable("Search was interrupted. Try again shortly."),
        Ok(Err(Failure::Unfinished)) | Err(_) => {
            unavailable("Search could not finish. Try again shortly.")
        }
    }
}

enum Failure {
    Interrupted,
    Unfinished,
}

impl From<rusqlite::Error> for Failure {
    fn from(error: rusqlite::Error) -> Self {
        match error.sqlite_error_code() {
            Some(ErrorCode::OperationInterrupted) => Self::Interrupted,
            _ => Self::Unfinished,
        }
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        match error
            .into_inner()
            .map(|inner| inner.downcast::<rusqlite::Error>())
        {
            Some(Ok(error)) => Self::from(*error),
            _ => Self::Unfinished,
        }
    }
}

fn hits(
    db: &Connection,
    owners: &RwLock<ThreadOwners>,
    needle: &str,
    limit: f64,
    thread: Option<&str>,
    allowed: Option<HashSet<String>>,
) -> Result<Vec<Hit>, Failure> {
    let rows = scan(db, needle, limit, thread, allowed)?;
    let mut paths: HashMap<String, HashSet<String>> = HashMap::new();
    let mut hits = Vec::with_capacity(rows.len());
    for row in rows {
        let Some((owner, name, task)) = owners
            .read()
            .expect("search owners lock")
            .0
            .get(&row.thread_id)
            .map(|owner| {
                let id = match &owner.owner {
                    Owner::Bot(id) => Owner::Bot(id.clone()),
                    Owner::Group(id) => Owner::Group(id.clone()),
                };
                (id, owner.name.clone(), owner.title.clone())
            })
        else {
            continue;
        };
        if !paths.contains_key(&row.thread_id) {
            paths.insert(row.thread_id.clone(), active_path(db, &row.thread_id)?);
        }
        let on_active_path = paths[&row.thread_id].contains(&row.message_id);
        let (snippet, match_start, match_length) = snippet(&row.haystack, needle);
        let (bot_id, group_id) = match owner {
            Owner::Bot(id) => (Some(id), None),
            Owner::Group(id) => (None, Some(id)),
        };
        hits.push(Hit {
            thread_id: row.thread_id,
            message_id: row.message_id,
            at: row.at,
            role: row.role,
            kind: row.kind,
            snippet,
            match_start,
            match_length,
            from: row.from,
            bot_id,
            group_id,
            name,
            task,
            on_active_path,
        });
    }
    Ok(hits)
}

fn like_pattern(needle: &str) -> String {
    let mut pattern = String::with_capacity(needle.len() + 2);
    pattern.push('%');
    for character in needle.chars() {
        if matches!(character, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(character);
    }
    pattern.push('%');
    pattern
}

fn scan(
    db: &Connection,
    needle: &str,
    limit: f64,
    thread: Option<&str>,
    allowed: Option<HashSet<String>>,
) -> rusqlite::Result<Vec<Row>> {
    db.create_scalar_function(
        "omb_search_lower",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |context| {
            Ok(match context.get_raw(0) {
                ValueRef::Text(text) => Some(String::from_utf8_lossy(text).to_lowercase()),
                _ => None,
            })
        },
    )?;
    let visibility = if let Some(allowed) = allowed {
        db.create_scalar_function(
            "omb_search_visible",
            1,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            move |context| Ok(allowed.contains(&context.get::<String>(0)?)),
        )?;
        "omb_search_visible(thread_id) AND "
    } else {
        ""
    };
    let pattern = like_pattern(needle);
    let statement = match thread {
        Some(_) => format!("{SCAN}WHERE {visibility}thread_id = ? AND {MATCHES}"),
        None => format!("{SCAN}WHERE {visibility}{MATCHES}"),
    };
    let mut statement = db.prepare(&statement)?;
    let read = |row: &rusqlite::Row<'_>| {
        let kind = number_or_text(row.get_ref(4)?);
        let haystack = if kind == "activity" {
            row.get_ref(6)?
        } else {
            row.get_ref(5)?
        };
        let from = number_or_text(row.get_ref(7)?);
        Ok(Row {
            thread_id: row.get(0)?,
            message_id: row.get(1)?,
            at: number_or_text(row.get_ref(2)?),
            role: number_or_text(row.get_ref(3)?),
            haystack: match haystack {
                ValueRef::Text(text) => String::from_utf8_lossy(text).into_owned(),
                _ => String::new(),
            },
            kind,
            from: js_truthy(&from).then_some(from),
        })
    };
    let rows = match thread {
        Some(thread) => statement.query_map((thread, &pattern, &pattern, limit), read)?,
        None => statement.query_map((&pattern, &pattern, limit), read)?,
    };
    rows.collect()
}

fn number_or_text(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Integer(number) => json!(number),
        ValueRef::Real(number) => js_number_value(number),
        ValueRef::Text(text) => Value::String(String::from_utf8_lossy(text).into_owned()),
        ValueRef::Null | ValueRef::Blob(_) => Value::Null,
    }
}

fn js_number_value(number: f64) -> Value {
    if number.fract() == 0.0 && number.abs() < 9_007_199_254_740_992.0 {
        json!(number as i64)
    } else {
        json!(number)
    }
}

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::String(text) => !text.is_empty(),
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
        Value::Bool(flag) => *flag,
        Value::Null => false,
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn active_path(db: &Connection, thread: &str) -> Result<HashSet<String>, Failure> {
    let leaf = active_leaf(db, thread)?;
    let mut statement = db.prepare_cached(
        "SELECT id, json_type(json, '$.parentId'), json_extract(json, '$.parentId')
           FROM messages WHERE thread_id = ?1 ORDER BY rowid",
    )?;
    let mut rows = statement.query([thread])?;
    let mut parents: HashMap<String, Option<String>> = HashMap::new();
    let mut previous: Option<String> = None;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let parent = match row.get::<_, Option<String>>(1)?.as_deref() {
            None => previous.take(),
            Some("text") => row.get::<_, Option<String>>(2)?.filter(|id| !id.is_empty()),
            Some(_) => None,
        };
        previous = Some(id.clone());
        parents.insert(id, parent);
    }
    let mut path = HashSet::new();
    let mut current = leaf;
    while let Some(id) = current {
        let Some(parent) = parents.get(&id) else {
            break;
        };
        if !path.insert(id) {
            break;
        }
        current = parent.clone();
    }
    Ok(path)
}

fn js_space(character: char) -> bool {
    character == '\u{feff}' || (character.is_whitespace() && character != '\u{85}')
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(js_space)
}

fn collapse_spaces(text: &str) -> String {
    let mut collapsed = String::with_capacity(text.len());
    let mut in_space = false;
    for character in text.chars() {
        if js_space(character) {
            if !in_space {
                collapsed.push(' ');
            }
            in_space = true;
        } else {
            collapsed.push(character);
            in_space = false;
        }
    }
    collapsed
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// UTF-16 offset and length of `needle` (already lowercase) in `text`, as JavaScript string indices.
fn match_span(text: &str, needle: &str) -> Option<(usize, usize)> {
    let folded = text.to_lowercase();
    let hit = utf16_len(&folded[..folded.find(needle)?]);
    let needle_len = utf16_len(needle);
    if utf16_len(&folded) == utf16_len(text) {
        return Some((hit, needle_len));
    }
    let (mut at, mut folded_at, mut start) = (0, 0, None);
    for character in text.chars() {
        let next = at + character.len_utf16();
        let folded_next = folded_at + character.to_lowercase().map(char::len_utf16).sum::<usize>();
        if start.is_none() && hit < folded_next {
            start = Some(at);
        }
        if hit + needle_len <= folded_next {
            let start = start?;
            return Some((start, next - start));
        }
        at = next;
        folded_at = folded_next;
    }
    None
}

fn splits_pair(units: &[u16], at: usize) -> bool {
    at > 0
        && at < units.len()
        && (0xd800..=0xdbff).contains(&units[at - 1])
        && (0xdc00..=0xdfff).contains(&units[at])
}

fn snippet(haystack: &str, needle: &str) -> (String, usize, usize) {
    let units: Vec<u16> = haystack.encode_utf16().collect();
    let (hit, length) = match_span(haystack, needle).unwrap_or((0, 0));
    let mut start = hit.saturating_sub(BEFORE_MATCH);
    let mut end = units.len().min(hit + length + AFTER_MATCH);
    if splits_pair(&units, start) {
        start -= 1;
    }
    if splits_pair(&units, end) {
        end += 1;
    }
    let head = if start > 0 { ELLIPSIS } else { "" };
    let body = collapse_spaces(&String::from_utf16_lossy(&units[start..end]));
    let tail = if end < units.len() { ELLIPSIS } else { "" };
    let snippet = format!("{head}{}{tail}", js_trim(&body));
    let (match_start, match_length) =
        match_span(&snippet, &collapse_spaces(needle)).unwrap_or((utf16_len(head), 0));
    (snippet, match_start, match_length)
}

/// `Math.min(Math.max(Number(raw) || 0, 1), 100)`; a fractional result stays fractional, as SQLite's
/// `LIMIT` then rejects it.
fn clamp_limit(raw: &str) -> f64 {
    let number = js_number(raw);
    let number = if number.is_nan() { 0.0 } else { number };
    number.clamp(1.0, MAX_LIMIT)
}

fn js_number(raw: &str) -> f64 {
    let text = js_trim(raw);
    if text.is_empty() {
        return 0.0;
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ] {
        if let Some(digits) = text.strip_prefix(prefix) {
            if digits.is_empty() {
                return f64::NAN;
            }
            return digits
                .chars()
                .try_fold(0.0, |total: f64, digit| {
                    digit
                        .to_digit(radix)
                        .map(|digit| total * f64::from(radix) + f64::from(digit))
                })
                .unwrap_or(f64::NAN);
        }
    }
    match text {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    let decimal = text
        .bytes()
        .all(|byte| byte.is_ascii_digit() || matches!(byte, b'+' | b'-' | b'.' | b'e' | b'E'));
    if !decimal {
        return f64::NAN;
    }
    text.parse().unwrap_or(f64::NAN)
}

#[cfg(test)]
mod tests {
    use super::*;

    type Stored<'a> = (
        &'a str,
        &'a str,
        i64,
        &'a str,
        &'a str,
        Option<&'a str>,
        &'a str,
    );

    fn database(rows: &[Stored<'_>]) -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE messages (thread_id TEXT NOT NULL, id TEXT NOT NULL, at INTEGER NOT NULL,
               role TEXT NOT NULL, kind TEXT NOT NULL, text TEXT, json TEXT NOT NULL,
               PRIMARY KEY (thread_id, id));
             CREATE TABLE thread_state (thread_id TEXT PRIMARY KEY, active_leaf_id TEXT);",
        )
        .unwrap();
        for row in rows {
            db.execute("INSERT INTO messages VALUES (?, ?, ?, ?, ?, ?, ?)", *row)
                .unwrap();
        }
        db
    }

    #[test]
    fn scoped_search_filters_hidden_threads_before_the_result_limit() {
        let db = database(&[
            (
                "hidden",
                "newest",
                3,
                "bot",
                "text",
                Some("needle private"),
                "{}",
            ),
            (
                "visible",
                "older",
                2,
                "bot",
                "text",
                Some("needle public"),
                "{}",
            ),
        ]);
        let visible = HashSet::from(["visible".to_owned()]);
        let rows = scan(&db, "needle", 1.0, None, Some(visible)).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].thread_id, "visible");
        assert_eq!(rows[0].message_id, "older");
    }

    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn text(&mut self, max: u64) -> String {
            const ALPHABET: &[char] = &[
                'a', 'B', 'z', ' ', '\t', '\n', '\u{a0}', '\u{85}', '\u{feff}', '\u{3000}', '%',
                '_', '\\', '"', '\'', '(', ')', '*', ':', '-', '^', 'Σ', 'σ', 'ς', 'İ', 'ß', 'K',
                'Å', '日', '本', '語', '한', '🐁', '🐭', 'é', 'e', '\u{301}', 'ǅ', 'ﬀ', 'A', 'N',
                'D', 'O', 'R',
            ];
            let length = self.next() % (max + 1);
            (0..length)
                .map(|_| ALPHABET[(self.next() % ALPHABET.len() as u64) as usize])
                .collect()
        }
    }

    #[test]
    fn random_queries_scan_without_errors_and_agree_with_unicode_lowercase() {
        let mut random = Random(0x9e37_79b9_7f4a_7c15);
        let texts: Vec<String> = (0..200).map(|_| random.text(80)).collect();
        let db = database(&[]);
        for (index, text) in texts.iter().enumerate() {
            let json = json!({ "id": index.to_string(), "tool": { "name": text } }).to_string();
            let kind = if index % 3 == 0 { "activity" } else { "text" };
            db.execute(
                "INSERT INTO messages VALUES ('thread', ?, ?, 'user', ?, ?, ?)",
                (index.to_string(), index as i64, kind, text, json),
            )
            .unwrap();
        }
        for _ in 0..1500 {
            let query = random.text(6);
            let needle = js_trim(&query).to_lowercase();
            if needle.is_empty() {
                continue;
            }
            let rows = scan(&db, &needle, MAX_LIMIT * 3.0, None, None).expect("LIKE scan");
            let expected = texts
                .iter()
                .filter(|text| text.to_lowercase().contains(&needle))
                .count();
            assert_eq!(rows.len(), expected, "{needle:?}");
            for row in rows {
                let (snippet, start, length) = snippet(&row.haystack, &needle);
                assert!(
                    start + length <= utf16_len(&snippet),
                    "{needle:?} in {:?}",
                    row.haystack
                );
                assert!(row.haystack.to_lowercase().contains(&needle));
            }
        }
    }

    #[test]
    fn query_text_never_reaches_the_sql_as_syntax() {
        let db = database(&[(
            "thread",
            "m",
            1,
            "user",
            "text",
            Some("50% off_now \\ \"quoted\" ) * NEAR"),
            "{}",
        )]);
        for (needle, found) in [
            ("50%", 1),
            ("5_%", 0),
            ("off_", 1),
            ("o_f", 0),
            ("\\", 1),
            ("\" ) *", 1),
            ("') or 1=1 --", 0),
            ("near", 1),
            ("%", 1),
            ("_", 1),
        ] {
            assert_eq!(
                scan(&db, needle, 40.0, None, None).unwrap().len(),
                found,
                "{needle}"
            );
        }
        assert_eq!(like_pattern("a%b_c\\"), "%a\\%b\\_c\\\\%");
    }

    #[test]
    fn patterns_longer_than_sqlite_allows_fail_like_node() {
        let db = database(&[("t", "m", 1, "user", "text", Some("x"), "{}")]);
        assert!(scan(&db, &"x".repeat(60_000), 40.0, None, None).is_err());
        assert!(scan(&db, "x", 2.5, None, None).is_err());
        assert!(scan(&db, "x", 2.0, None, None).is_ok());
    }

    #[test]
    fn limits_follow_javascript_number_coercion() {
        for (raw, limit) in [
            ("0", 1.0),
            ("1", 1.0),
            ("100", 100.0),
            ("101", 100.0),
            ("abc", 1.0),
            ("-5", 1.0),
            (" 7 ", 7.0),
            ("0x10", 16.0),
            ("0b11", 3.0),
            ("1e1", 10.0),
            ("2.5", 2.5),
            ("Infinity", 100.0),
            ("infinity", 1.0),
            ("NaN", 1.0),
            ("1_0", 1.0),
            ("0x", 1.0),
            ("\u{feff}9\u{a0}", 9.0),
        ] {
            assert_eq!(clamp_limit(raw), limit, "{raw:?}");
        }
    }

    #[test]
    fn snippets_count_javascript_string_indices() {
        assert_eq!(
            snippet("Hello World", "world"),
            ("Hello World".into(), 6, 5)
        );
        assert_eq!(snippet("🐁 mouse", "mouse"), ("🐁 mouse".into(), 3, 5));
        assert_eq!(snippet("İstanbul", "stan"), ("İstanbul".into(), 1, 4));
        let long = format!("{}needle{}", "a".repeat(100), "b".repeat(200));
        let (text, start, length) = snippet(&long, "needle");
        assert_eq!(
            text,
            format!(
                "{ELLIPSIS}{}needle{}{ELLIPSIS}",
                "a".repeat(60),
                "b".repeat(90)
            )
        );
        assert_eq!((start, length), (61, 6));
        let pair = format!("{}🐁needle", "a".repeat(9));
        let shifted = format!("🐁{}needle", "a".repeat(59));
        assert_eq!(snippet(&shifted, "needle").0, shifted);
        assert_eq!(snippet(&pair, "needle").1, 11);
        assert_eq!(snippet("a  \n b", "a \n b"), ("a b".into(), 0, 3));
    }

    #[test]
    fn active_path_chains_rows_without_parents_and_skips_other_branches() {
        let db = database(&[
            ("t", "a", 1, "user", "text", Some("x"), r#"{"id":"a"}"#),
            ("t", "b", 2, "bot", "text", Some("x"), r#"{"id":"b"}"#),
            (
                "t",
                "c",
                3,
                "user",
                "text",
                Some("x"),
                r#"{"id":"c","parentId":"a"}"#,
            ),
            (
                "t",
                "d",
                4,
                "bot",
                "text",
                Some("x"),
                r#"{"id":"d","parentId":null}"#,
            ),
        ]);
        let path = |leaf: Option<&str>| {
            db.execute("DELETE FROM thread_state", []).unwrap();
            if let Some(leaf) = leaf {
                db.execute("INSERT INTO thread_state VALUES ('t', ?)", [leaf])
                    .unwrap();
            }
            let Ok(path) = active_path(&db, "t") else {
                panic!("active path");
            };
            let mut ids: Vec<_> = path.into_iter().collect();
            ids.sort();
            ids
        };
        assert_eq!(path(None), ["d"]);
        assert_eq!(path(Some("c")), ["a", "c"]);
        assert_eq!(path(Some("b")), ["a", "b"]);
        assert_eq!(path(Some("")), ["d"]);
    }

    #[test]
    fn the_first_owner_of_a_thread_names_the_hit() {
        let bots = [
            json!({ "id": "b1", "name": "One", "threadId": "main", "tasks": [{ "threadId": "main", "title": "New thread" }] }),
            json!({ "id": "b2", "name": "Two", "threadId": "other", "tasks": [{ "threadId": "main" }] }),
        ];
        let groups = [
            json!({ "id": "g", "name": "Room", "threadId": "room", "tasks": [{ "threadId": "room", "title": "Room" }, { "threadId": "other", "title": "x" }] }),
        ];
        let owners = ThreadOwners::from_roster(&bots, &groups);
        let main = &owners.0["main"];
        assert!(matches!(&main.owner, Owner::Bot(id) if id == "b1"));
        assert_eq!(main.title, Some(json!("New thread")));
        let other = &owners.0["other"];
        assert!(matches!(&other.owner, Owner::Bot(id) if id == "b2"));
        assert_eq!(other.title, None);
        assert!(matches!(&owners.0["room"].owner, Owner::Group(id) if id == "g"));
    }
}
