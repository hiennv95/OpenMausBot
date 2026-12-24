//! Where a bot finds the saved Skill Burger it runs by name (`findWorkflowSkill` and `workflowSkillListed` of pinned
//! Node's `skill-burger/store.ts`): the shared skills library's copy tagged "workflow", else one still kept as the bot's
//! own skill. Its revision binds the instructions' hash and the workflow, so a run never goes on with a changed burger
//! unnoticed.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::skill_burger::format::{WORKFLOW_FILE, WORKFLOW_TAG, parse_workflow};
use crate::skills::md::is_skill_name;
use crate::skills::own::OwnSkills;

/// `skillsLibraryRoot`.
pub fn library_root(data_dir: &Path) -> PathBuf {
    data_dir.join("skills-library")
}

fn hex(text: &Value, len: usize) -> bool {
    text.as_str().is_some_and(|text| {
        text.len() == len
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn strings(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().all(Value::is_string))
}

fn entry_valid(entry: &Value) -> bool {
    static TAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[a-z0-9][a-z0-9-]{0,23}\z").expect("tag"));
    let Some(object) = entry.as_object() else {
        return false;
    };
    let optional_string = |key: &str| object.get(key).is_none_or(Value::is_string);
    ["name", "description", "source", "importedAt"]
        .iter()
        .all(|key| object.get(*key).is_some_and(Value::is_string))
        && hex(&entry["sha256"], 64)
        && matches!(entry["reviewState"].as_str(), Some("approved" | "disabled"))
        && object.get("everyBot").is_none_or(Value::is_boolean)
        && optional_string("license")
        && optional_string("compatibility")
        && object.get("tags").is_none_or(|tags| {
            tags.as_array().is_some_and(|tags| {
                tags.len() <= 8
                    && tags
                        .iter()
                        .all(|tag| tag.as_str().is_some_and(|tag| TAG.is_match(tag)))
            })
        })
        && strings(&entry["warnings"])
        && strings(&entry["skippedFiles"])
}

/// `readSkillLibraryIndexState`: None when the index can't be read, is invalid, or a skill rename is still being recovered.
pub fn library_index(root: &Path) -> Option<Map<String, Value>> {
    match fs::symlink_metadata(root.join("rename-recovery").join("intent.json")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        _ => return None,
    }
    let bytes = match fs::read(root.join("index.json")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(Map::new()),
        Err(_) => return None,
    };
    let index: Map<String, Value> = serde_json::from_slice(&bytes).ok()?;
    index.values().all(entry_valid).then_some(index)
}

fn tagged(entry: Option<&Value>) -> bool {
    entry
        .and_then(|entry| entry["tags"].as_array())
        .is_some_and(|tags| tags.iter().any(|tag| tag == WORKFLOW_TAG))
}

fn parsed(path: Option<PathBuf>) -> Option<Value> {
    let text = fs::read_to_string(path?).ok()?;
    parse_workflow(&serde_json::from_str(&text).ok()?)
}

/// `revision`: sha256 of the instructions' hash, a NUL, and the workflow as JSON.
pub fn revision(instruction_sha256: &str, workflow: &Value) -> String {
    crate::skills::files::sha256_hex(format!("{instruction_sha256}\0{workflow}").as_bytes())
}

fn is_burger_source(entry: &Value) -> bool {
    entry["source"]
        .as_str()
        .is_some_and(|source| source.starts_with("skill-burger"))
}

/// A saved burger: its workflow and revision.
pub struct Found {
    pub workflow: Value,
    pub sha256: String,
}

/// `findWorkflowSkill`.
pub fn find_workflow_skill(
    own: &OwnSkills,
    bot_id: &str,
    name: &str,
    root: &Path,
) -> Option<Found> {
    if !is_skill_name(name) {
        return None;
    }
    let index = library_index(root).unwrap_or_default();
    if let Some(entry) = index.get(name).filter(|entry| tagged(Some(entry)))
        && let Some(workflow) = parsed(Some(root.join("skills").join(name).join(WORKFLOW_FILE)))
    {
        let sha256 = revision(entry["sha256"].as_str().unwrap_or_default(), &workflow);
        return Some(Found { workflow, sha256 });
    }
    let manifest = own.manifest(bot_id);
    let entry = manifest.get(name).filter(|entry| is_burger_source(entry))?;
    let folder = own.directory(bot_id, name, entry.as_object()?)?;
    let workflow = parsed(Some(folder.join(WORKFLOW_FILE)))?;
    let sha256 = revision(entry["sha256"].as_str().unwrap_or_default(), &workflow);
    Some(Found { workflow, sha256 })
}

/// `workflowSkillListed`: None when the bot's manifest or the library index can't be read and neither lists it.
pub fn workflow_skill_listed(
    own: &OwnSkills,
    bot_id: &str,
    name: &str,
    root: &Path,
) -> Option<bool> {
    if !is_skill_name(name) {
        return Some(false);
    }
    let manifest = own.manifest_if_readable(bot_id);
    if manifest
        .as_ref()
        .and_then(|manifest| manifest.get(name))
        .is_some_and(is_burger_source)
    {
        return Some(true);
    }
    let index = library_index(root);
    if tagged(index.as_ref().and_then(|index| index.get(name))) {
        return Some(true);
    }
    (index.is_some() && manifest.is_some()).then_some(false)
}
