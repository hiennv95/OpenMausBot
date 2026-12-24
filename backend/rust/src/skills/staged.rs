//! Skill writes a bot proposed and a person has not decided yet (`skills.ts` staged writes of pinned Node), at
//! `skill-state/<bot>/staged.json`.

use std::path::PathBuf;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use super::files::read_json;
use super::md::is_skill_name;
use super::own::OwnSkills;

fn sha_like(value: Option<&Value>) -> bool {
    static SHA: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[a-f0-9]{64}\z").expect("sha256"));
    value
        .and_then(Value::as_str)
        .is_some_and(|text| SHA.is_match(text))
}

fn strings(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_array)
        .is_some_and(|items| items.iter().all(Value::is_string))
}

/// `stagedSkillWriteSchema`.
fn valid(entry: &Value) -> bool {
    let Some(entry) = entry.as_object() else {
        return false;
    };
    let string = |key: &str| entry.get(key).is_some_and(Value::is_string);
    let action = entry.get("action").and_then(Value::as_str);
    let files = entry
        .get("files")
        .and_then(Value::as_array)
        .is_some_and(|files| {
            files.iter().all(|file| {
                file.get("path").is_some_and(Value::is_string)
                    && file.get("content").is_some_and(Value::is_string)
            })
        });
    let ok = string("id")
        && matches!(action, Some("create" | "update"))
        && entry
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(is_skill_name)
        && string("gist")
        && string("source")
        && files
        && sha_like(entry.get("sha256"))
        && entry
            .get("referencesSha256")
            .is_none_or(|sha| sha_like(Some(sha)))
        && strings(entry.get("warnings"))
        && strings(entry.get("skippedFiles"))
        && string("createdAt")
        && entry
            .get("baseSha256")
            .is_none_or(|sha| sha_like(Some(sha)))
        && entry.get("baseAppliedStageId").is_none_or(Value::is_string);
    ok && (action != Some("update")
        || (entry.contains_key("baseSha256") && entry.contains_key("baseAppliedStageId")))
}

pub struct StagedWrites {
    data_dir: PathBuf,
}

impl StagedWrites {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    fn path(&self, bot_id: &str) -> PathBuf {
        self.data_dir
            .join("skill-state")
            .join(bot_id)
            .join("staged.json")
    }

    /// `readStaged`: a store that does not parse counts as empty.
    pub fn writes(&self, bot_id: &str) -> Map<String, Value> {
        let Some(store) = read_json(&self.path(bot_id)) else {
            return Map::new();
        };
        match store.get("writes").and_then(Value::as_object) {
            Some(writes) if writes.values().all(valid) => writes.clone(),
            _ => Map::new(),
        }
    }

    /// `listStagedSkillWrites` as `stagedSkillListing` shows them: oldest first, without their files.
    pub fn listing(&self, bot_id: &str, own: &OwnSkills) -> Vec<Value> {
        let manifest = own.manifest(bot_id);
        let mut writes: Vec<Value> = self
            .writes(bot_id)
            .into_values()
            .filter(|entry| {
                let name = entry["name"].as_str().unwrap_or_default();
                manifest
                    .get(name)
                    .and_then(|skill| skill.get("appliedStageId"))
                    != entry.get("id")
            })
            .collect();
        writes.sort_by(|a, b| {
            crate::memory::store::locale_compare(
                a["createdAt"].as_str().unwrap_or_default(),
                b["createdAt"].as_str().unwrap_or_default(),
            )
        });
        for entry in &mut writes {
            if let Some(entry) = entry.as_object_mut() {
                for key in ["files", "baseSha256", "baseAppliedStageId"] {
                    entry.shift_remove(key);
                }
            }
        }
        writes
    }
}
