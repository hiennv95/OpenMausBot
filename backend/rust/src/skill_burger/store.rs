//! Saved Skill Burgers (`skill-burger/store.ts` of pinned Node): ordinary skill folders (SKILL.md and workflow.json)
//! in the shared skills library, tagged "workflow" and on for every bot. A bot runs one by name; one kept as a bot's own
//! skill from before still runs until it moves. The revision binds the instructions' hash and the workflow, so a run or
//! an edit never acts on a copy that changed unnoticed.

use std::collections::HashSet;
use std::fs;
use std::sync::{LazyLock, Mutex};

use regex::Regex;
use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;

use crate::skill_burger::format::{
    WORKFLOW_FILE, WORKFLOW_TAG, case_of, parse_workflow, render_skill_md,
};
use crate::skills::folder::FolderFile;
use crate::skills::library::{Install, Library};
use crate::skills::md::is_skill_name;
use crate::skills::own::OwnSkills;

pub const WORKFLOW_MAX_BYTES: usize = 256 * 1024;
const SAVERS_FILE: &str = "skill-burger-savers.json";
const NAME_RULE: &str = "Use lowercase letters, numbers and hyphens for the name.";

/// Pinned Node's changes run one at a time on its one thread: a check and the write it allows are never split by another.
static CHANGES: Mutex<()> = Mutex::new(());

fn one_change() -> std::sync::MutexGuard<'static, ()> {
    CHANGES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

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
    let _one = one_change();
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

/// Why a burger was not saved or renamed.
#[derive(Debug, PartialEq, Eq)]
pub enum NotSaved {
    Stale,
    Taken,
    Error(String),
}

impl From<Refused> for NotSaved {
    fn from(refused: Refused) -> Self {
        match refused {
            Refused::Stale => Self::Stale,
            Refused::Error(why) => Self::Error(why),
        }
    }
}

/// `savers`: who saved each burger (a person's key), so only they or an admin change it.
fn savers(library: &Library) -> Map<String, Value> {
    fs::read(library.root().join(SAVERS_FILE))
        .ok()
        .and_then(|bytes| crate::json_input::from_slice::<Value>(&bytes).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

fn set_saver(library: &Library, name: &str, saver: Option<&str>, from: Option<&str>) {
    let mut all = savers(library);
    if let Some(from) = from {
        all.shift_remove(from);
    }
    match saver.filter(|saver| !saver.is_empty()) {
        Some(saver) => {
            all.insert(name.to_owned(), json!(saver));
        }
        None => {
            all.shift_remove(name);
        }
    }
    let text = format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(all)).unwrap_or_default()
    );
    if let Err(error) =
        crate::skills::library::write_private(&library.root().join(SAVERS_FILE), &text)
    {
        eprintln!("[skill-burgers] could not record who saved a Skill Burger: {error}");
    }
}

/// `saverOf`.
pub fn saver_of(library: &Library, name: &str) -> Option<String> {
    savers(library).get(name)?.as_str().map(str::to_owned)
}

/// `readWorkflowSkill`: a saved burger's instructions and workflow.
pub fn read_workflow_skill(library: &Library, name: &str) -> Option<Value> {
    let found = library_burger(library, name)?;
    let text = fs::read_to_string(library.skill_dir(name).join("SKILL.md")).ok()?;
    Some(json!({ "text": text, "workflow": found.workflow }))
}

/// Every name the library or one of the bots' own skills holds.
fn taken(library: &Library, own: &OwnSkills, bot_ids: &[String]) -> HashSet<String> {
    library
        .index()
        .keys()
        .cloned()
        .chain(
            bot_ids
                .iter()
                .flat_map(|bot| own.manifest(bot).keys().cloned().collect::<Vec<_>>()),
        )
        .collect()
}

/// `workflowSkillName`: a name from the summary's first words, free among `taken`.
fn workflow_skill_name(summary: &str, taken: &HashSet<String>) -> String {
    static NOT_WORDS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}\s-]").expect("a fixed pattern"));
    let plain: String = summary
        .to_lowercase()
        .chars()
        .filter(|ch| !matches!(ch, '\'' | '\u{2019}'))
        .nfkd()
        .collect();
    let words: String = NOT_WORDS
        .replace_all(&plain, " ")
        .chars()
        .filter(|ch| {
            ch.is_ascii_lowercase()
                || ch.is_ascii_digit()
                || *ch == '-'
                || ch.is_whitespace()
                || *ch == '\u{feff}'
        })
        .collect();
    let stem = words
        .split(|ch: char| ch == '-' || ch.is_whitespace() || ch == '\u{feff}')
        .filter(|word| !word.is_empty())
        .take(6)
        .collect::<Vec<_>>()
        .join("-");
    let stem = stem[..stem.len().min(48)].trim_end_matches('-');
    let stem = if stem.is_empty() {
        "saved-workflow"
    } else {
        stem
    };
    if !taken.contains(stem) {
        return stem.to_owned();
    }
    (2u64..)
        .map(|n| format!("{stem}-{n}"))
        .find(|name| !taken.contains(name))
        .expect("a free number")
}

/// What `saveWorkflowSkill` is given: `name` is the person's own, or none to make one from the summary.
pub struct Save<'a> {
    pub workflow: &'a Value,
    pub name: Option<&'a str>,
    pub origin: Option<&'a str>,
    pub saved_by: Option<&'a str>,
}

/// `saveWorkflowSkill`: a run for every chat and every bot, under a name that neither the library nor a bot's own skills hold.
/// The same run saved again from the same bot is the copy already there.
pub fn save_workflow_skill(
    library: &Library,
    own: &OwnSkills,
    bot_ids: &[String],
    save: &Save,
) -> Result<Value, NotSaved> {
    let checked = parse_workflow(save.workflow)
        .ok_or_else(|| NotSaved::Error("This run can't be saved as a skill.".into()))?;
    let asked = save
        .name
        .map(crate::js_data::trim)
        .filter(|name| !name.is_empty());
    let _one = one_change();
    if asked.is_none() {
        let same = checked.to_string();
        let already = list_workflow_skills(library).into_iter().find(|skill| {
            skill["botId"].as_str() == save.origin
                && skill["name"]
                    .as_str()
                    .and_then(|name| library_burger(library, name))
                    .is_some_and(|found| found.workflow.to_string() == same)
        });
        if let Some(already) = already {
            return Ok(already);
        }
    }
    let names = taken(library, own, bot_ids);
    let name = match asked {
        Some(asked) if !is_skill_name(asked) => return Err(NotSaved::Error(NAME_RULE.into())),
        Some(asked) if names.contains(asked) => return Err(NotSaved::Taken),
        Some(asked) => asked.to_owned(),
        None => workflow_skill_name(checked["summary"].as_str().unwrap_or_default(), &names),
    };
    let saved = write(library, &name, &checked, save.origin).map_err(NotSaved::Error)?;
    set_saver(library, &name, save.saved_by, None);
    Ok(saved)
}

/// `removeWorkflowSkill`: takes away the copy with this hash, so it never removes one someone changed since.
pub fn remove_workflow_skill(
    library: &Library,
    name: &str,
    sha256: Option<&str>,
) -> Result<(), Refused> {
    let _one = one_change();
    let found = library_burger(library, name).ok_or(Refused::Stale)?;
    erase(library, name, sha256.unwrap_or(&found.sha256))?;
    set_saver(library, name, None, None);
    Ok(())
}

/// `renameWorkflowSkill`: the same burger under a new name, with its SKILL.md written for that name.
pub fn rename_workflow_skill(
    library: &Library,
    own: &OwnSkills,
    bot_ids: &[String],
    (name, to): (&str, &str),
    sha256: Option<&str>,
) -> Result<Value, NotSaved> {
    let _one = one_change();
    let found = library_burger(library, name)
        .filter(|found| {
            sha256
                .filter(|sha256| !sha256.is_empty())
                .is_none_or(|sha256| found.sha256 == sha256)
        })
        .ok_or(NotSaved::Stale)?;
    if !is_skill_name(to) {
        return Err(NotSaved::Error(NAME_RULE.into()));
    }
    if taken(library, own, bot_ids).contains(to) {
        return Err(NotSaved::Taken);
    }
    let renamed =
        write(library, to, &found.workflow, found.bot_id.as_deref()).map_err(NotSaved::Error)?;
    if let Err(refused) = erase(library, name, &found.sha256) {
        let _ = erase(library, to, renamed["sha256"].as_str().unwrap_or_default());
        return Err(refused.into());
    }
    set_saver(library, to, saver_of(library, name).as_deref(), Some(name));
    Ok(renamed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workflow(summary: &str) -> Value {
        json!({
            "version": 1, "summary": summary, "args": {},
            "steps": [{ "id": "note", "kind": "file", "label": "Write the note", "path": "note.txt", "content": "hi" }],
        })
    }

    #[test]
    fn a_name_comes_from_the_summary_and_stays_free() {
        let none = HashSet::new();
        assert_eq!(
            workflow_skill_name("Don\u{2019}t miss: R\u{e9}sum\u{e9} review, weekly!", &none),
            "dont-miss-re-sume-review-weekly"
        );
        assert_eq!(
            workflow_skill_name("\u{65e5}\u{672c}", &none),
            "saved-workflow"
        );
        let held = HashSet::from(["daily-brief".to_owned(), "daily-brief-2".to_owned()]);
        assert_eq!(workflow_skill_name("Daily brief", &held), "daily-brief-3");
    }

    #[test]
    fn a_burger_is_saved_renamed_and_removed_only_as_it_was_read() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::new(dir.path().to_path_buf());
        let own = OwnSkills::new(dir.path().to_path_buf());
        let flow = workflow("Daily brief");
        let save = |name: Option<&str>| {
            save_workflow_skill(
                &library,
                &own,
                &[],
                &Save {
                    workflow: &flow,
                    name,
                    origin: Some("b1"),
                    saved_by: Some("p_one"),
                },
            )
        };
        let saved = save(None).unwrap();
        assert_eq!(saved["name"], "daily-brief");
        assert_eq!(save(None).unwrap()["name"], "daily-brief");
        assert_eq!(save(Some("daily-brief")), Err(NotSaved::Taken));
        assert_eq!(save(Some("../out")), Err(NotSaved::Error(NAME_RULE.into())));
        assert_eq!(saver_of(&library, "daily-brief").as_deref(), Some("p_one"));

        let rename = |to: &str, sha256: Option<&str>| {
            rename_workflow_skill(&library, &own, &[], ("daily-brief", to), sha256)
        };
        assert_eq!(rename("brief", Some("old")), Err(NotSaved::Stale));
        assert_eq!(
            rename("../out", None),
            Err(NotSaved::Error(NAME_RULE.into()))
        );
        let renamed = rename("brief", saved["sha256"].as_str()).unwrap();
        assert_eq!(renamed["name"], "brief");
        assert!(library_burger(&library, "daily-brief").is_none());
        assert_eq!(saver_of(&library, "daily-brief"), None);
        assert_eq!(saver_of(&library, "brief").as_deref(), Some("p_one"));

        assert!(matches!(
            remove_workflow_skill(&library, "brief", Some("old")),
            Err(Refused::Stale)
        ));
        assert!(remove_workflow_skill(&library, "brief", renamed["sha256"].as_str()).is_ok());
        assert!(library_burger(&library, "brief").is_none());
        assert_eq!(saver_of(&library, "brief"), None);
    }
}
