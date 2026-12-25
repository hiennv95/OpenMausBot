//! What another server kept of a bot's memory, taken in once: its journal rows and the facts its bots learned about the
//! person. Pinned Node: server/memory-journal.ts `adoptMemoryJournal`, server/profile-learned.ts `adoptLearned`.

use super::journal::{JOURNAL_MAX_BYTES, MemoryJournal};
use super::store::write_atomic;
use super::update::fact_identity;
use crate::js_data;
use regex::Regex;
use serde_json::{Map, Number, Value, json};
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::LazyLock;

const WINDOW: f64 = 500.0;
const FOREIGN: &str = "This change was made on another computer, so it cannot be reverted here.";
pub(super) const MAX_KEPT: usize = 200;
pub(super) const MAX_REMOVED: usize = 500;
const ABOUT_ME_MAX_UNITS: usize = 24_000;
pub(super) const JS_SPACE: &str = r"[\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]";

/// A whole number JavaScript prints without a point or an exponent, as one: `1.0` and `1e3` are `1` and `1000` once Node has read them.
pub fn as_js_numbers(value: &mut Value) {
    match value {
        Value::Number(number) if !number.is_i64() && !number.is_u64() => {
            if let Some(float) = number.as_f64()
                && float.fract() == 0.0
                && float.abs() < 9.0e18
            {
                *number = Number::from(float as i64);
            }
        }
        Value::Array(list) => list.iter_mut().for_each(as_js_numbers),
        Value::Object(fields) => fields.values_mut().for_each(as_js_numbers),
        _ => {}
    }
}

fn is_entry(value: &Value) -> bool {
    let Some(row) = value.as_object() else {
        return false;
    };
    row.get("id").is_some_and(Value::is_string)
        && row.get("at").is_some_and(Value::is_number)
        && row.get("path").is_some_and(Value::is_string)
        && row.get("kind").is_some_and(Value::is_string)
}

/// `Number(row.at) || 0` of a stored line.
fn stamp(line: &str) -> f64 {
    let Ok(row) = crate::json_input::from_str::<Value>(line) else {
        return 0.0;
    };
    let at = match row.get("at") {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(0.0),
        Some(Value::String(text)) => js_data::number(text),
        Some(Value::Bool(true)) => 1.0,
        _ => 0.0,
    };
    if at.is_nan() { 0.0 } else { at }
}

fn private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
    }
    #[cfg(not(unix))]
    fs::create_dir_all(path)
}

/// `adoptMemoryJournal`: another server's changes to this bot's memory, by id, in time order among this server's own. They
/// describe that server's files, so none of them can be reverted here. How many were added.
pub fn adopt_journal(journal: &MemoryJournal, bot: &str, entries: &[Value]) -> io::Result<usize> {
    let _turn = journal.turn();
    let held = journal.read(bot, WINDOW);
    let ids: HashSet<&str> = held.iter().filter_map(|row| row["id"].as_str()).collect();
    let added: Vec<String> = entries
        .iter()
        .filter(|entry| is_entry(entry) && entry["id"].as_str().is_some_and(|id| !ids.contains(id)))
        .map(|entry| {
            let mut row = entry.clone();
            as_js_numbers(&mut row);
            let fields = row.as_object_mut().expect("an entry is a record");
            fields.insert("botId".into(), json!(bot));
            fields.insert("before".into(), Value::Null);
            fields.insert("canRevert".into(), json!(false));
            fields.insert("revertUnavailableReason".into(), json!(FOREIGN));
            row.to_string()
        })
        .collect();
    if added.is_empty() {
        return Ok(0);
    }
    let file = journal.file(bot);
    let kept = fs::read(&file)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    let mut rows: Vec<(f64, usize, String)> = kept
        .split('\n')
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .chain(added.iter().cloned())
        .enumerate()
        .map(|(index, line)| (stamp(&line), index, line))
        .collect();
    rows.sort_by(|a, b| {
        a.0.partial_cmp(&b.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.1.cmp(&b.1))
    });
    let text: Vec<String> = rows.into_iter().map(|row| row.2).collect();
    if let Some(dir) = file.parent() {
        private_dir(dir)?;
    }
    write_atomic(&file, &format!("{}\n", text.join("\n")))?;
    journal.trim(bot, JOURNAL_MAX_BYTES);
    Ok(added.len())
}

/// `profile-learned.json` as `load()` reads it: anything that is not what it should be is left out, a file that cannot be read is empty.
pub struct Learned {
    pub learned: Vec<Value>,
    pub removed: Vec<String>,
    pub forgotten: Vec<String>,
}

fn fact_shaped(fact: &Value) -> bool {
    ["id", "text", "line", "botId", "botName"]
        .iter()
        .all(|key| fact.get(key).is_some_and(Value::is_string))
        && fact.get("at").is_some_and(Value::is_number)
}

pub fn load_learned(data_dir: &Path) -> Learned {
    let empty = || Learned {
        learned: Vec::new(),
        removed: Vec::new(),
        forgotten: Vec::new(),
    };
    let Ok(bytes) = fs::read(data_dir.join("profile-learned.json")) else {
        return empty();
    };
    let Ok(Value::Object(file)) =
        crate::json_input::from_str::<Value>(&String::from_utf8_lossy(&bytes))
    else {
        return empty();
    };
    let strings = |key: &str| -> Vec<String> {
        file.get(key)
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    Learned {
        learned: file
            .get("learned")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter(|fact| fact_shaped(fact))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default(),
        removed: strings("removed"),
        forgotten: strings("forgotten"),
    }
}

pub(super) fn save_learned(data_dir: &Path, file: &Learned) -> io::Result<()> {
    let mut record = Map::new();
    record.insert("learned".into(), Value::Array(file.learned.clone()));
    record.insert("removed".into(), json!(file.removed));
    record.insert("forgotten".into(), json!(file.forgotten));
    let text = serde_json::to_string_pretty(&Value::Object(record)).map_err(io::Error::other)?;
    write_atomic(&data_dir.join("profile-learned.json"), &format!("{text}\n"))
}

pub(super) fn line_identity(line: &str) -> String {
    fact_identity(&without_mark(line))
}

/// A line of About me without `aboutMeLine`'s date and bot.
pub(super) fn without_mark(line: &str) -> std::borrow::Cow<'_, str> {
    static MARK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"^{JS_SPACE}*-{JS_SPACE}*[0-9]{{4}}-[0-9]{{2}}-[0-9]{{2}} · learned by [^·\n]* · "
        ))
        .expect("learned line")
    });
    MARK.replace(line, "")
}

pub(super) fn last<T: Clone>(list: &[T], most: usize) -> Vec<T> {
    list[list.len().saturating_sub(most)..].to_vec()
}

/// `appendAboutMe`: the lines after what About me says, or `None` where it would pass 24,000 characters.
pub(super) fn append_about_me(about_me: &str, lines: &[&str]) -> Option<String> {
    if lines.is_empty() {
        return Some(about_me.to_owned());
    }
    let base = about_me.trim_end_matches(js_data::is_whitespace);
    let next = if base.is_empty() {
        lines.join("\n")
    } else {
        format!("{base}\n{}", lines.join("\n"))
    };
    (next.encode_utf16().count() <= ABOUT_ME_MAX_UNITS).then_some(next)
}

/// `learnedState`: what bots learned about the person, and what the person removed of it.
pub fn learned_state(data_dir: &Path) -> (Vec<Value>, Vec<String>) {
    let file = load_learned(data_dir);
    (file.learned, file.removed)
}

/// `adoptLearned`: each fact neither removed here nor already in About me is added to it once, and its removals are
/// remembered here too. `None` where About me has no room for them. The new text and how many lines were added.
pub fn adopt_learned(
    data_dir: &Path,
    facts: &[Value],
    removed: &[String],
    about_me: &str,
) -> io::Result<Option<(String, usize)>> {
    let file = load_learned(data_dir);
    let identity = |fact: &Value| fact_identity(fact["text"].as_str().unwrap_or_default());
    let tombstones: HashSet<&str> = file
        .removed
        .iter()
        .chain(removed)
        .map(String::as_str)
        .collect();
    let mut known: HashSet<String> = file
        .learned
        .iter()
        .map(identity)
        .chain(about_me.split('\n').map(line_identity))
        .collect();
    let mut held: HashSet<String> = file
        .learned
        .iter()
        .flat_map(|fact| {
            [
                fact["id"].as_str().unwrap_or_default().to_owned(),
                identity(fact),
            ]
        })
        .collect();
    let mut lines: Vec<&str> = Vec::new();
    let mut kept: Vec<Value> = Vec::new();
    for fact in facts {
        let key = identity(fact);
        if key.is_empty() || tombstones.contains(key.as_str()) {
            continue;
        }
        let id = fact["id"].as_str().unwrap_or_default();
        if !held.contains(id) && !held.contains(&key) {
            kept.push(fact.clone());
            held.insert(id.to_owned());
            held.insert(key.clone());
        }
        if known.insert(key) {
            lines.push(fact["line"].as_str().unwrap_or_default());
        }
    }
    let Some(next) = append_about_me(about_me, &lines) else {
        return Ok(None);
    };
    let mut removals: Vec<String> = Vec::new();
    for one in file.removed.iter().chain(removed) {
        if !removals.contains(one) {
            removals.push(one.clone());
        }
    }
    let removals = last(&removals, MAX_REMOVED);
    if !kept.is_empty() || removals != file.removed {
        let mut learned = file.learned.clone();
        for mut fact in kept {
            as_js_numbers(&mut fact);
            learned.push(fact);
        }
        save_learned(
            data_dir,
            &Learned {
                learned: last(&learned, MAX_KEPT),
                removed: removals,
                forgotten: file.forgotten,
            },
        )?;
    }
    Ok(Some((next, lines.len())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fact(id: &str, text: &str) -> Value {
        json!({"id": id, "text": text, "line": format!("- 2026-12-01 · learned by Ada · {text}"), "botId": "b", "botName": "Ada", "at": 1})
    }

    #[test]
    fn a_fact_is_added_to_about_me_once_and_never_after_the_person_removed_it() {
        let dir = tempfile::tempdir().unwrap();
        let (next, added) = adopt_learned(dir.path(), &[fact("1", "Likes tea")], &[], "Hi")
            .unwrap()
            .unwrap();
        assert_eq!(
            (added, next.as_str()),
            (1, "Hi\n- 2026-12-01 · learned by Ada · Likes tea")
        );
        let again = adopt_learned(dir.path(), &[fact("1", "Likes tea")], &[], &next).unwrap();
        assert_eq!(again.unwrap().1, 0);
        let removed = adopt_learned(
            dir.path(),
            &[fact("2", "Has a dog")],
            &["Has a dog".into()],
            &next,
        )
        .unwrap();
        assert_eq!(removed.unwrap().1, 0);
        assert_eq!(load_learned(dir.path()).learned.len(), 1);
        assert_eq!(load_learned(dir.path()).removed, ["Has a dog"]);
    }

    #[test]
    fn a_line_that_would_pass_the_limit_is_refused_and_nothing_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let full = "x".repeat(23_990);
        assert!(
            adopt_learned(dir.path(), &[fact("1", "Likes tea")], &[], &full)
                .unwrap()
                .is_none()
        );
        assert!(!dir.path().join("profile-learned.json").exists());
    }

    #[test]
    fn a_line_learned_from_chats_is_known_by_its_fact() {
        assert_eq!(
            line_identity("- 2026-12-01 · learned by Ada · Likes tea."),
            "Likes tea"
        );
        assert_eq!(line_identity("- Likes tea"), "Likes tea");
    }

    #[test]
    fn journal_rows_arrive_once_in_time_order_and_cannot_be_reverted() {
        let dir = tempfile::tempdir().unwrap();
        let files =
            std::sync::Arc::new(super::super::store::MemoryFiles::new(dir.path().to_owned()));
        let journal = MemoryJournal::new(files);
        let row = |id: &str, at: i64| json!({"id": id, "at": at, "path": "MEMORY.md", "kind": "edited", "canRevert": true, "before": "x"});
        let rows = [row("b", 20), row("a", 10), json!({"id": 1}), row("a", 10)];
        assert_eq!(adopt_journal(&journal, "bot", &rows).unwrap(), 3);
        assert_eq!(adopt_journal(&journal, "bot", &rows).unwrap(), 0);
        let read = journal.read("bot", 500.0);
        assert_eq!(
            read.iter()
                .map(|row| row["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["b", "a", "a"]
        );
        assert!(read.iter().all(|row| row["canRevert"] == false
            && row["before"].is_null()
            && row["botId"] == "bot"));
    }
}
