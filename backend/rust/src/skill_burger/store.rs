//! Saved Skill Burgers (`skill-burger/store.ts` of pinned Node): ordinary skill folders (SKILL.md and workflow.json)
//! in the shared skills library, tagged "workflow" and on for every bot. A bot runs one by name; one kept as a bot's own
//! skill from before still runs until it moves. The revision binds the instructions' hash and the workflow, so a run or
//! an edit never acts on a copy that changed unnoticed.

use std::fs;

use serde_json::{Value, json};

use crate::skill_burger::format::{
    WORKFLOW_FILE, WORKFLOW_TAG, case_of, parse_workflow, render_skill_md,
};
use crate::skills::folder::FolderFile;
use crate::skills::library::{Install, Library};
use crate::skills::md::is_skill_name;
use crate::skills::own::OwnSkills;

pub const WORKFLOW_MAX_BYTES: usize = 256 * 1024;

fn tagged(entry: Option<&Value>) -> bool {
    entry
        .and_then(|entry| entry["tags"].as_array())
        .is_some_and(|tags| tags.iter().any(|tag| tag == WORKFLOW_TAG))
}

fn parsed(path: &std::path::Path) -> Option<Value> {
    let bytes = fs::read(path).ok()?;
    parse_workflow(&crate::json_input::from_slice(&bytes).ok()?)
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

/// `burgerBotOf`: the bot a saved burger was made with.
fn burger_bot(source: &str) -> Option<String> {
    source
        .strip_prefix("skill-burger:")
        .filter(|bot| !bot.is_empty())
        .map(str::to_owned)
}

/// A saved burger: its workflow and revision.
pub struct Found {
    pub workflow: Value,
    pub sha256: String,
    pub instruction_sha256: String,
    pub bot_id: Option<String>,
}

/// `readAt(GLOBAL, name)`: the library's copy.
pub fn library_burger(library: &Library, name: &str) -> Option<Found> {
    if !is_skill_name(name) {
        return None;
    }
    let index = library.index();
    let entry = index.get(name).filter(|entry| tagged(Some(entry)))?;
    let workflow = parsed(&library.skill_dir(name).join(WORKFLOW_FILE))?;
    let instruction = entry["sha256"].as_str().unwrap_or_default().to_owned();
    Some(Found {
        sha256: revision(&instruction, &workflow),
        workflow,
        instruction_sha256: instruction,
        bot_id: burger_bot(entry["source"].as_str().unwrap_or_default()),
    })
}

/// `findWorkflowSkill`: the burger every chat uses, else one of the bot's own not moved yet.
pub fn find_workflow_skill(
    own: &OwnSkills,
    library: &Library,
    bot_id: &str,
    name: &str,
) -> Option<Found> {
    if let Some(found) = library_burger(library, name) {
        return Some(found);
    }
    if !is_skill_name(name) {
        return None;
    }
    let manifest = own.manifest(bot_id);
    let entry = manifest.get(name).filter(|entry| is_burger_source(entry))?;
    let folder = own.directory(bot_id, name, entry.as_object()?)?;
    let workflow = parsed(&folder.join(WORKFLOW_FILE))?;
    let instruction = entry["sha256"].as_str().unwrap_or_default().to_owned();
    Some(Found {
        sha256: revision(&instruction, &workflow),
        workflow,
        instruction_sha256: instruction,
        bot_id: Some(bot_id.to_owned()),
    })
}

/// `workflowSkillListed`: None when the bot's manifest or the library index can't be read and neither lists it.
pub fn workflow_skill_listed(
    own: &OwnSkills,
    library: &Library,
    bot_id: &str,
    name: &str,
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
    let index = library.index_state(false).ok();
    if tagged(index.as_ref().and_then(|index| index.get(name))) {
        return Some(true);
    }
    (index.is_some() && manifest.is_some()).then_some(false)
}

/// `listed`: a saved burger as lists show it.
fn listed(
    name: &str,
    workflow: &Value,
    sha256: &str,
    saved_at: &str,
    bot_id: Option<&str>,
) -> Value {
    let layers: Vec<Value> = workflow["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|step| {
            let mut layer =
                json!({ "id": step["id"], "kind": step["kind"], "label": step["label"] });
            if step["kind"] == "app" {
                layer["app"] = step["app"].clone();
            }
            if step["kind"] == "decide" {
                layer["cases"] = step["cases"].clone();
            }
            if let Some((decide, case)) = case_of(step) {
                layer["on"] = json!({ "decide": decide, "case": case });
            }
            layer
        })
        .collect();
    let mut out = json!({ "name": name, "summary": workflow["summary"], "sha256": sha256, "savedAt": saved_at });
    if let Some(bot) = bot_id {
        out["botId"] = json!(bot);
    }
    out["layers"] = Value::Array(layers);
    out["args"] = json!(
        workflow["args"]
            .as_object()
            .map(|args| args.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default()
    );
    out
}

/// `listWorkflowSkills`: every saved burger whose files are as saved, newest first.
pub fn list_workflow_skills(library: &Library) -> Vec<Value> {
    let index = library.index();
    let mut out: Vec<Value> = library
        .list()
        .into_iter()
        .filter(|skill| {
            skill["enabled"] == true
                && skill["tags"]
                    .as_array()
                    .is_some_and(|tags| tags.iter().any(|tag| tag == WORKFLOW_TAG))
        })
        .filter_map(|skill| {
            let name = skill["name"].as_str()?.to_owned();
            let found = library_burger(library, &name)?;
            let saved_at = index[&name]["importedAt"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            Some(listed(
                &name,
                &found.workflow,
                &found.sha256,
                &saved_at,
                found.bot_id.as_deref(),
            ))
        })
        .collect();
    out.sort_by(|a, b| b["savedAt"].as_str().cmp(&a["savedAt"].as_str()));
    out
}

/// `write`: a checked workflow under `name` for every chat; the caller made sure the name is free.
fn write(
    library: &Library,
    name: &str,
    workflow: &Value,
    origin: Option<&str>,
) -> Result<Value, String> {
    let body = format!(
        "{}\n",
        serde_json::to_string_pretty(workflow).unwrap_or_default()
    );
    if body.len() > WORKFLOW_MAX_BYTES {
        return Err("This run is too large to save as a skill.".into());
    }
    library.install(Install {
        name: name.to_owned(),
        instructions: render_skill_md(name, workflow),
        source: origin.map_or_else(
            || "skill-burger".to_owned(),
            |bot| format!("skill-burger:{bot}"),
        ),
        tags: Some(vec![WORKFLOW_TAG.to_owned()]),
        approved: true,
        files: vec![FolderFile {
            path: WORKFLOW_FILE.into(),
            content: body.into_bytes(),
            executable: false,
        }],
        ..Install::default()
    })?;
    library.set_every_bot(name, true)?;
    list_workflow_skills(library)
        .into_iter()
        .find(|skill| skill["name"] == name)
        .ok_or_else(|| "The skill was saved but can't be read back.".to_owned())
}

/// What `erase` and `replaceWorkflowSkill` answer when they can't act.
pub enum Refused {
    /// The copy changed since it was read.
    Stale,
    Error(String),
}

/// `erase`: takes away the copy with this revision.
fn erase(library: &Library, name: &str, sha256: &str) -> Result<(), Refused> {
    let found = library_burger(library, name)
        .filter(|found| found.sha256 == sha256)
        .ok_or(Refused::Stale)?;
    match library.retire(name, &found.instruction_sha256) {
        Ok(true) => Ok(()),
        Ok(false) => Err(Refused::Stale),
        Err(error) => Err(Refused::Error(error)),
    }
}

/// `replaceWorkflowSkill`: puts a changed workflow in place of the copy with `sha256`, under the same name; the old
/// copy comes back if the new one can't be written.
pub fn replace_workflow_skill(
    library: &Library,
    name: &str,
    workflow: &Value,
    sha256: &str,
) -> Result<Value, Refused> {
    let checked = crate::skill_burger::format::check_workflow(workflow).map_err(Refused::Error)?;
    let found = library_burger(library, name)
        .filter(|found| found.sha256 == sha256)
        .ok_or(Refused::Stale)?;
    erase(library, name, &found.sha256)?;
    let written = write(library, name, &checked, found.bot_id.as_deref());
    if written.is_err() {
        let _ = write(library, name, &found.workflow, found.bot_id.as_deref());
    }
    written.map_err(Refused::Error)
}
