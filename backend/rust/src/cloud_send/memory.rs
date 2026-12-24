//! `GET` and `POST /api/cloud-send/memory`: a move's memory (what bots noted, what they learned about the person, and each
//! team's shared context). Pinned Node: server/cloud-send-memory.ts.
//!
//! The memory of bots belongs to the part of this server that keeps it, which a move does not reach into. Both routes answer
//! only where nothing is kept: a read says there is none, and a merge of nothing changes nothing. Where any memory file, journal,
//! learned fact or team context exists, or a merge would add something, the request is refused whole and nothing is read or written.

use rustix::fs::{AtFlags, statat};
use serde_json::Value;
use std::fs::File;

pub const BODY_MAX: usize = 16 * 1024 * 1024;
const JOURNAL_ROWS: usize = 500;

/// Files of the data folder that hold what the person's bots learned, or what teams share.
const GLOBAL_FILES: [&str; 3] = [
    "profile-learned.json",
    "section-contexts.json",
    "team-memory.json",
];

fn id(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

pub fn bot_id(text: &str) -> bool {
    id(text)
}

fn longest(value: Option<&Value>, most: usize) -> Option<&str> {
    value?.as_str().filter(|text| text.chars().count() <= most)
}

fn list<'a>(value: &'a Value, most: usize) -> Option<&'a Vec<Value>> {
    value.as_array().filter(|list| list.len() <= most)
}

pub struct Merge {
    pub bot: Option<String>,
    /// Whether the body asks for anything to be merged at all.
    pub adds: bool,
    /// Whether it carries an `about`, which reads the learned facts kept here even when it adds none.
    pub about: bool,
}

fn learned_fact(value: &Value) -> bool {
    let Some(fact) = value.as_object() else {
        return false;
    };
    [
        ("id", 100),
        ("text", 400),
        ("line", 600),
        ("botId", 128),
        ("botName", 200),
    ]
    .iter()
    .all(|(name, most)| longest(fact.get(*name), *most).is_some())
        && fact.get("at").is_some_and(Value::is_number)
}

/// `{ v: 1, bot?, files?, journal?, about?, teams? }` as Node's schema reads it; None where it refuses the body.
pub fn merge_asked(body: &Value) -> Option<Merge> {
    let object = body.as_object()?;
    (object.get("v").and_then(Value::as_f64) == Some(1.0)).then_some(())?;
    let bot = match object.get("bot") {
        None => None,
        Some(bot) => Some(bot.as_str().filter(|bot| id(bot))?.to_owned()),
    };
    let mut adds = false;
    if let Some(files) = object.get("files") {
        let files = list(files, 2_000)?;
        for file in files {
            let file = file.as_object()?;
            longest(file.get("path"), 300)?;
            longest(file.get("text"), 512 * 1024)?;
        }
        adds |= !files.is_empty();
    }
    if let Some(journal) = object.get("journal") {
        let journal = list(journal, JOURNAL_ROWS)?;
        journal.iter().all(Value::is_object).then_some(())?;
        adds |= !journal.is_empty();
    }
    if let Some(about) = object.get("about") {
        let about = about.as_object()?;
        let learned = list(about.get("learned")?, 500)?;
        learned.iter().all(learned_fact).then_some(())?;
        let removed = list(about.get("removed")?, 1_000)?;
        removed
            .iter()
            .all(|one| longest(Some(one), 400).is_some())
            .then_some(())?;
        adds |= !learned.is_empty() || !removed.is_empty();
    }
    if let Some(teams) = object.get("teams") {
        let teams = list(teams, 200)?;
        for team in teams {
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
        adds |= !teams.is_empty();
    }
    Some(Merge {
        bot,
        adds,
        about: object.contains_key("about"),
    })
}

fn exists(root: &File, path: &str) -> bool {
    statat(root, path, AtFlags::SYMLINK_NOFOLLOW).is_ok()
}

/// Whether anything is kept that a read would have to report: the person's learned facts, team contexts and memory.
pub fn globals_kept(root: &File) -> bool {
    GLOBAL_FILES.iter().any(|name| exists(root, name))
}

/// Whether a bot has a memory file, a topic folder or a journal.
pub fn bot_kept(root: &File, bot: &str) -> bool {
    [
        format!("workspaces/{bot}/MEMORY.md"),
        format!("workspaces/{bot}/memory"),
        format!("memory-journal/{bot}.ndjson"),
    ]
    .iter()
    .any(|path| exists(root, path))
}

/// Whether learned facts are kept, which a merge of an empty `about` would read and could rewrite.
pub fn learned_kept(root: &File) -> bool {
    exists(root, "profile-learned.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_merge_is_read_as_the_schema_reads_it() {
        assert!(!merge_asked(&json!({"v": 1})).unwrap().adds);
        assert!(
            merge_asked(&json!({"v": 1, "bot": "a", "files": [{"path": "p", "text": "t"}]}))
                .unwrap()
                .adds
        );
        assert!(!merge_asked(&json!({"v": 1, "about": {"learned": [], "removed": []}, "teams": [], "files": [], "journal": []})).unwrap().adds);
        for refused in [
            json!({"v": 2}),
            json!({"v": 1, "bot": "a b"}),
            json!({"v": 1, "files": [{"path": "p"}]}),
            json!({"v": 1, "journal": [1]}),
            json!({"v": 1, "about": {"learned": []}}),
            json!({"v": 1, "teams": [{"section": "s", "memory": []}]}),
            json!({"v": 1, "teams": [{"section": "s", "context": null}]}),
            json!([]),
        ] {
            assert!(merge_asked(&refused).is_none(), "{refused}");
        }
        assert!(
            merge_asked(
                &json!({"v": 1, "teams": [{"section": "s", "context": null, "memory": []}]})
            )
            .unwrap()
            .adds
        );
    }

    #[test]
    fn memory_is_kept_where_a_file_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let root = File::open(dir.path()).unwrap();
        assert!(!globals_kept(&root) && !bot_kept(&root, "b1"));
        std::fs::create_dir_all(dir.path().join("workspaces/b1")).unwrap();
        assert!(!bot_kept(&root, "b1"));
        std::fs::write(dir.path().join("workspaces/b1/MEMORY.md"), "x").unwrap();
        assert!(bot_kept(&root, "b1") && !bot_kept(&root, "b2"));
        std::fs::write(dir.path().join("team-memory.json"), "{}").unwrap();
        assert!(globals_kept(&root));
    }
}
