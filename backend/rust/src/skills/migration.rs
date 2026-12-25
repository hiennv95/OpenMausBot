//! Per-bot skill copies move into the shared library when the library is switched on, and come back when it is switched
//! off (`skills-library-migration.ts` of pinned Node). Originals are archived write-once, and a manifest entry is dropped
//! only after its archive and assignment are durable.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::files::{EntryState, directory_state, entry_exists, sha256_hex};
use super::library::{
    Departments, Install, Library, LibraryBot, copy_folder, pretty, write_private,
};
use super::md::is_skill_name;
use super::own::{OwnSkills, folder_digest, normalize_entry};

const PENDING_FILE: &str = "pending-assignments.json";
const RESTORED_SLOTS_FILE: &str = "restored-archive-slots.json";

/// Saves a bot's assigned skills.
pub type SaveAssigned<'a> = &'a dyn Fn(&str, &[String]);

/// One bot whose skills a sweep moves or puts back.
pub struct SweepBot {
    pub id: String,
    pub section: Option<String>,
    pub assigned_skills: Option<Vec<String>>,
}

fn outcome(bot_id: &str, name: &str, outcome: &str, detail: Option<String>) -> Value {
    let mut row = json!({ "botId": bot_id, "name": name, "outcome": outcome });
    if let Some(detail) = detail {
        row["detail"] = json!(detail);
    }
    row
}

fn now_iso() -> String {
    jiff::Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn sorted_unique(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in names {
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out.sort_by_key(|name| name.encode_utf16().collect::<Vec<_>>());
    out
}

/// `restoreManifestEntry`: re-creates a private entry for a copy the library archived; an existing entry with other
/// content wins.
pub fn restore_manifest_entry(
    own: &OwnSkills,
    bot_id: &str,
    name: &str,
    entry: &Value,
) -> Result<(), String> {
    if !is_skill_name(name) {
        return Err("invalid skill name".into());
    }
    let Some(parsed) = normalize_entry(entry) else {
        return Err("the restored skill entry is invalid".into());
    };
    let mut manifest = own.manifest(bot_id);
    if let Some(existing) = manifest.get(name).and_then(Value::as_object).cloned() {
        if existing.get("sha256") != parsed.get("sha256") {
            return Err(format!(
                "skill \"{name}\" already exists with different content"
            ));
        }
        if existing.get("storageRevision").is_none() {
            return Ok(());
        }
        let mut without = existing;
        without.shift_remove("storageRevision");
        manifest.insert(name.to_owned(), Value::Object(without));
    } else {
        manifest.insert(name.to_owned(), Value::Object(parsed));
    }
    own.write_manifest(bot_id, &manifest)
        .map_err(|error| error.to_string())
}

/// `archiveSkillDirectory`.
pub fn archive_skill_directory(
    source: &Path,
    archive: &Path,
    expect_sha256: &str,
) -> Result<(), String> {
    if let Some(parent) = archive.parent() {
        super::files::make_private_dir(parent).map_err(|error| error.to_string())?;
    }
    let mut destination = archive.to_path_buf();
    if destination.exists() {
        let stem = format!("{}.{expect_sha256}", archive.display());
        destination = PathBuf::from(&stem);
        let mut suffix = 1;
        while destination.exists() {
            destination = PathBuf::from(format!("{stem}.{suffix}"));
            suffix += 1;
        }
    }
    if let Err(error) = fs::rename(source, &destination) {
        if error.raw_os_error() != Some(rustix::io::Errno::XDEV.raw_os_error()) {
            return Err(error.to_string());
        }
        copy_folder(source, &destination).map_err(|error| error.to_string())?;
    }
    let archived = fs::read(destination.join("SKILL.md")).map_err(|error| error.to_string())?;
    if sha256_hex(&archived) != expect_sha256 {
        return Err("the archived copy does not match the reviewed sha256".into());
    }
    Ok(())
}

pub fn read_pending(library: &Library) -> BTreeMap<String, Vec<String>> {
    let Some(value) = fs::read(library.root().join(PENDING_FILE))
        .ok()
        .and_then(|bytes| crate::json_input::from_slice::<Value>(&bytes).ok())
    else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for (bot_id, names) in value.as_object().into_iter().flatten() {
        if let Some(names) = names
            .as_array()
            .filter(|names| names.iter().all(Value::is_string))
        {
            out.insert(
                bot_id.clone(),
                names
                    .iter()
                    .map(|name| name.as_str().unwrap_or_default().to_owned())
                    .collect(),
            );
        }
    }
    out
}

/// The pending file keeps the order its bots were first written in, as a JavaScript object does.
fn read_pending_ordered(library: &Library) -> Vec<(String, Vec<String>)> {
    let Some(value) = fs::read(library.root().join(PENDING_FILE))
        .ok()
        .and_then(|bytes| crate::json_input::from_slice::<Value>(&bytes).ok())
    else {
        return Vec::new();
    };
    value
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(bot_id, names)| {
            let names = names
                .as_array()
                .filter(|names| names.iter().all(Value::is_string))?;
            Some((
                bot_id.clone(),
                names
                    .iter()
                    .map(|name| name.as_str().unwrap_or_default().to_owned())
                    .collect(),
            ))
        })
        .collect()
}

fn write_pending(library: &Library, assignments: &[(String, Vec<String>)]) -> Result<(), String> {
    let mut out = Map::new();
    for (bot_id, names) in assignments {
        out.insert(bot_id.clone(), json!(names));
    }
    write_private(
        &library.root().join(PENDING_FILE),
        &pretty(&Value::Object(out)),
    )
    .map_err(|error| error.to_string())
}

/// `removeManifestEntry`.
fn remove_manifest_entry(
    own: &OwnSkills,
    bot_id: &str,
    name: &str,
    expect: &str,
) -> Result<(), String> {
    if !is_skill_name(name) {
        return Err("invalid skill name".into());
    }
    let mut manifest = own.manifest(bot_id);
    let Some(entry) = manifest.get(name) else {
        return Ok(());
    };
    if text(entry, "sha256") != expect {
        return Err(format!(
            "skill \"{name}\" changed since it was read — leaving it in place"
        ));
    }
    manifest.shift_remove(name);
    own.write_manifest(bot_id, &manifest)
        .map_err(|error| error.to_string())?;
    own.sync_links(bot_id);
    Ok(())
}

/// `migrateBotSkillsToLibrary`: (outcomes, the names now assigned to the bot).
pub fn migrate_bot(
    own: &OwnSkills,
    library: &Library,
    bot_id: &str,
) -> Result<(Vec<Value>, Vec<String>), String> {
    if library.recovery_pending() {
        return Err("skill rename recovery is unresolved".into());
    }
    let mut outcomes = Vec::new();
    let mut assigned: Vec<String> = Vec::new();
    let mut copies: Vec<(String, Map<String, Value>)> = own
        .manifest(bot_id)
        .into_iter()
        .map(|(name, entry)| (name, entry.as_object().cloned().unwrap_or_default()))
        .collect();
    copies.sort_by(|a, b| crate::memory::store::locale_compare(&a.0, &b.0));
    for (name, entry) in copies {
        let skipped = |detail: String| outcome(bot_id, &name, "skipped", Some(detail));
        let directory = own.directory(bot_id, &name, &entry);
        let Some(directory) = directory.filter(|_| own.intact(bot_id, &name, &entry)) else {
            outcomes.push(skipped(
                "stored SKILL.md is missing or changed after review".into(),
            ));
            continue;
        };
        match fs::read_dir(&directory) {
            Ok(names) => {
                if names.flatten().any(|one| one.file_name() != "SKILL.md") {
                    outcomes.push(skipped(
                        "skill has auxiliary files — keeping its complete private directory".into(),
                    ));
                    continue;
                }
            }
            Err(_) => {
                outcomes.push(skipped(
                    "could not inspect the private skill directory".into(),
                ));
                continue;
            }
        }
        let instructions = match fs::read(directory.join("SKILL.md")) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(error) => {
                outcomes.push(skipped(format!(
                    "could not read the stored SKILL.md: {error}"
                )));
                continue;
            }
        };
        let sha256 = text(&Value::Object(entry.clone()), "sha256").to_owned();
        if sha256_hex(instructions.as_bytes()) != sha256 {
            outcomes.push(skipped("stored SKILL.md changed after review".into()));
            continue;
        }
        let enabled = entry.get("enabled") == Some(&Value::Bool(true));
        let existing = library.index().get(&name).cloned();
        if let Some(existing) = &existing {
            let approved = text(existing, "reviewState") == "approved";
            if approved
                && !library
                    .list()
                    .iter()
                    .find(|skill| text(skill, "name") == name)
                    .is_some_and(|skill| skill["enabled"] == true)
            {
                outcomes.push(skipped(format!("the library copy of \"{name}\" changed after review — repair or retire it before migrating")));
                continue;
            }
            if text(existing, "sha256") != sha256 {
                outcomes.push(skipped(format!(
                    "the library already has a different \"{name}\" — rename one of them"
                )));
                continue;
            }
            if approved != enabled {
                outcomes.push(skipped(format!(
                    "the library \"{name}\" is {} while this bot had it {} — align them before migrating",
                    if approved { "enabled" } else { "disabled" },
                    if enabled { "enabled" } else { "disabled" }
                )));
                continue;
            }
            outcomes.push(outcome(
                bot_id,
                &name,
                "deduplicated",
                Some("identical sha256 already in the library".into()),
            ));
        } else {
            let optional = |key: &str| entry.get(key).and_then(Value::as_str).map(str::to_owned);
            let installed = library.install(Install {
                name: name.clone(),
                description: optional("description"),
                instructions: instructions.clone(),
                source: optional("source").unwrap_or_default(),
                license: optional("license"),
                compatibility: optional("compatibility"),
                approved: enabled,
                package: entry.get("package").cloned(),
                ..Install::default()
            });
            if let Err(error) = installed {
                outcomes.push(skipped(error));
                continue;
            }
            outcomes.push(outcome(bot_id, &name, "migrated", None));
        }
        if enabled {
            let mut pending = read_pending_ordered(library);
            let mut names: Vec<String> = pending
                .iter()
                .find(|(id, _)| id == bot_id)
                .map(|(_, names)| names.clone())
                .unwrap_or_default();
            names.extend(assigned.iter().cloned());
            names.push(name.clone());
            let names = sorted_unique(names);
            match pending.iter_mut().find(|(id, _)| id == bot_id) {
                Some((_, slot)) => *slot = names,
                None => pending.push((bot_id.to_owned(), names)),
            }
            if let Err(error) = write_pending(library, &pending) {
                outcomes.push(skipped(format!(
                    "could not record the assignment durably: {error}"
                )));
                continue;
            }
        }
        let archive = library.root().join("archive").join(bot_id).join(&name);
        if let Err(error) = archive_skill_directory(&directory, &archive, &sha256) {
            outcomes.push(skipped(format!("archiving failed: {error}")));
            continue;
        }
        if let Err(error) = remove_manifest_entry(own, bot_id, &name, &sha256) {
            outcomes.push(skipped(error));
            continue;
        }
        if enabled {
            assigned.push(name);
        }
    }
    Ok((outcomes, assigned))
}

/// `runSkillsLibraryBootSweep`: each bot's copies moved into the library and its assignments merged; `patch` saves a
/// bot's new assignments.
pub fn boot_sweep(
    own: &OwnSkills,
    library: &Library,
    bots: &[SweepBot],
    patch: Option<SaveAssigned>,
) -> Result<Value, String> {
    if library.recovery_pending() {
        return Err("skill rename recovery is unresolved".into());
    }
    let mut outcomes = Vec::new();
    let mut assignments = Map::new();
    let pending = if patch.is_some() {
        read_pending(library)
    } else {
        BTreeMap::new()
    };
    for bot in bots {
        let (rows, assigned) = migrate_bot(own, library, &bot.id)?;
        outcomes.extend(rows);
        let current = bot.assigned_skills.clone().unwrap_or_default();
        let merged = sorted_unique(
            pending
                .get(&bot.id)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .chain(assigned)
                .chain(current.iter().cloned()),
        );
        if merged == current {
            continue;
        }
        if let Some(patch) = patch {
            patch(&bot.id, &merged);
        }
        assignments.insert(bot.id.clone(), json!(merged));
    }
    if patch.is_some() && (!pending.is_empty() || !read_pending(library).is_empty()) {
        write_pending(library, &[])?;
    }
    Ok(json!({ "ranAt": now_iso(), "outcomes": outcomes, "assignments": assignments }))
}

fn restored_slots(library: &Library) -> Vec<(String, Vec<String>)> {
    let Some(value) = fs::read(library.root().join(RESTORED_SLOTS_FILE))
        .ok()
        .and_then(|bytes| crate::json_input::from_slice::<Value>(&bytes).ok())
    else {
        return Vec::new();
    };
    value
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(bot_id, slots)| {
            let slots = slots
                .as_array()
                .filter(|slots| slots.iter().all(Value::is_string))?;
            Some((
                bot_id.clone(),
                slots
                    .iter()
                    .map(|slot| slot.as_str().unwrap_or_default().to_owned())
                    .collect(),
            ))
        })
        .collect()
}

fn base_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn mark_slots_restored(library: &Library, bot_id: &str, slots: &[PathBuf]) {
    let mut all = restored_slots(library);
    let mut done: Vec<String> = all
        .iter()
        .find(|(id, _)| id == bot_id)
        .map(|(_, slots)| slots.clone())
        .unwrap_or_default();
    if slots.iter().all(|slot| done.contains(&base_name(slot))) {
        return;
    }
    for slot in slots {
        let name = base_name(slot);
        if !done.contains(&name) {
            done.push(name);
        }
    }
    let done = sorted_unique(done);
    match all.iter_mut().find(|(id, _)| id == bot_id) {
        Some((_, slot)) => *slot = done,
        None => all.push((bot_id.to_owned(), done)),
    }
    let mut out = Map::new();
    for (id, slots) in all {
        out.insert(id, json!(slots));
    }
    if let Err(error) = write_private(
        &library.root().join(RESTORED_SLOTS_FILE),
        &pretty(&Value::Object(out)),
    ) {
        eprintln!("[skills-library] could not record restored archive slots: {error}");
    }
}

/// The name an archive slot holds: a second archive of one name adds `.<sha256>` and maybe `.<n>`.
fn slot_name(slot: &str) -> String {
    static SUFFIX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\.[a-f0-9]{64}(?:\.\d+)?\z").expect("archive slot suffix"));
    SUFFIX.replace(slot, "").into_owned()
}

fn archived_copies(library: &Library, bot_id: &str) -> Vec<(String, Vec<PathBuf>)> {
    let restored: Vec<String> = restored_slots(library)
        .into_iter()
        .find(|(id, _)| id == bot_id)
        .map(|(_, slots)| slots)
        .unwrap_or_default();
    let folder = library.root().join("archive").join(bot_id);
    let Ok(entries) = fs::read_dir(&folder) else {
        return Vec::new();
    };
    let mut slots: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    slots.sort_by_key(|slot| slot.encode_utf16().collect::<Vec<_>>());
    let mut copies: Vec<(String, Vec<PathBuf>)> = Vec::new();
    for slot in slots {
        if restored.contains(&slot) {
            continue;
        }
        let name = slot_name(&slot);
        if !is_skill_name(&name) {
            continue;
        }
        let path = folder.join(&slot);
        match copies.iter_mut().find(|(one, _)| *one == name) {
            Some((_, paths)) => paths.push(path),
            None => copies.push((name, vec![path])),
        }
    }
    copies
}

fn copy_matches(directory: &Path, entry: &Value) -> bool {
    let Ok(bytes) = fs::read(directory.join("SKILL.md")) else {
        return false;
    };
    if sha256_hex(String::from_utf8_lossy(&bytes).as_bytes()) != text(entry, "sha256") {
        return false;
    }
    let Some(expected) = entry
        .get("filesSha256")
        .and_then(Value::as_str)
        .filter(|sha| !sha.is_empty())
    else {
        return true;
    };
    let files: Vec<String> = entry["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    folder_digest(directory, &files).as_deref() == Some(expected)
}

/// `libraryManifestEntry`: the shared entry supplies everything the private entry carried except the bot's own switch.
fn library_manifest_entry(entry: &Value) -> Value {
    let mut out = json!({
        "description": entry["description"], "enabled": entry["reviewState"] == "approved", "source": entry["source"],
        "sha256": entry["sha256"], "importedAt": entry["importedAt"], "warnings": entry["warnings"], "skippedFiles": entry["skippedFiles"],
    });
    for key in ["license", "compatibility", "filesSha256"] {
        if entry
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty())
        {
            out[key] = entry[key].clone();
        }
    }
    if entry["files"]
        .as_array()
        .is_some_and(|files| !files.is_empty())
    {
        out["files"] = entry["files"].clone();
    }
    for key in ["github", "package"] {
        if entry.get(key).is_some_and(Value::is_object) {
            out[key] = entry[key].clone();
        }
    }
    out
}

fn adopt_skill_directory(source: &Path, skills_root: &Path, name: &str) -> Result<PathBuf, String> {
    if directory_state(skills_root) == EntryState::Missing {
        super::files::make_private_dir(skills_root).map_err(|error| error.to_string())?;
    }
    if directory_state(skills_root) != EntryState::Directory {
        return Err("the workspace skills path is not a directory".into());
    }
    let target = skills_root.join(name);
    let staged = skills_root.join(format!(".restore-{name}-{}", uuid::Uuid::new_v4()));
    let done = copy_folder(source, &staged)
        .map_err(|error| error.to_string())
        .and_then(|()| {
            if entry_exists(&target) {
                return Err("the skill path appeared during the restore".to_owned());
            }
            fs::rename(&staged, &target).map_err(|error| error.to_string())
        });
    if let Err(error) = done {
        let _ = fs::remove_dir_all(&staged);
        return Err(error);
    }
    Ok(target)
}

/// `restoreBotSkillsFromLibrary`: puts back the copies a switched-off library would otherwise hide: archived ones, then
/// approved ones the bot has.
pub fn restore_bot(
    own: &OwnSkills,
    library: &Library,
    bot: &SweepBot,
    departments: &Departments,
    archived_only: bool,
) -> Vec<Value> {
    let mut outcomes = Vec::new();
    let index = library.index();
    let assigned = bot.assigned_skills.clone().unwrap_or_default();
    let grant = library.grant_for(
        &LibraryBot {
            id: bot.id.clone(),
            section: bot.section.clone(),
        },
        &assigned,
        departments,
    );
    let skills_root = own.workspace_dir(&bot.id).join("skills");
    let pending = read_pending(library)
        .get(&bot.id)
        .cloned()
        .unwrap_or_default();
    let wanted = |name: &str| {
        pending.iter().any(|one| one == name) || grant(&json!({ "name": name, "everyBot": index.get(name).map(|entry| entry["everyBot"].clone()) })).is_some()
    };
    let restore = |outcomes: &mut Vec<Value>,
                   name: &str,
                   source: &Path,
                   entry: &Value|
     -> Result<(), String> {
        let target = adopt_skill_directory(source, &skills_root, name)?;
        if let Err(error) = restore_manifest_entry(own, &bot.id, name, entry) {
            let _ = fs::remove_dir_all(&target);
            return Err(error);
        }
        own.sync_links(&bot.id);
        outcomes.push(outcome(&bot.id, name, "restored", None));
        Ok(())
    };
    let copies = archived_copies(library, &bot.id);
    for (name, slots) in &copies {
        let skip = |detail: &str| outcome(&bot.id, name, "skipped", Some(detail.to_owned()));
        let attempt = (|| -> Result<Option<Value>, String> {
            if let Some(state) = own.manifest(&bot.id).get(name).cloned() {
                if entry_exists(&skills_root.join(name)) {
                    mark_slots_restored(library, &bot.id, slots);
                    return Ok(None);
                }
                let Some(slot) = slots.iter().find(|slot| copy_matches(slot, &state)) else {
                    return Ok(Some(skip(
                        "the archived copy no longer matches this bot's entry",
                    )));
                };
                restore(&mut outcomes, name, slot, &state)?;
                mark_slots_restored(library, &bot.id, slots);
                return Ok(None);
            }
            let Some(entry) = index.get(name) else {
                return Ok(Some(skip("the library no longer has this skill")));
            };
            if !wanted(name) {
                return Ok(Some(skip("the skill is not assigned to this bot")));
            }
            if entry_exists(&skills_root.join(name)) {
                return Ok(Some(skip(
                    "a private skill with this name is already in place",
                )));
            }
            if let Some(slot) = slots.iter().find(|slot| copy_matches(slot, entry)) {
                restore(&mut outcomes, name, slot, &library_manifest_entry(entry))?;
                mark_slots_restored(library, &bot.id, slots);
                return Ok(None);
            }
            if text(entry, "reviewState") != "approved" {
                return Ok(Some(skip("the library copy is switched off")));
            }
            if !copy_matches(&library.skill_dir(name), entry) {
                return Ok(Some(skip("the library copy changed after review")));
            }
            restore(
                &mut outcomes,
                name,
                &library.skill_dir(name),
                &library_manifest_entry(entry),
            )?;
            mark_slots_restored(library, &bot.id, slots);
            Ok(None)
        })();
        match attempt {
            Ok(Some(row)) => outcomes.push(row),
            Ok(None) => {}
            Err(error) => outcomes.push(skip(&error)),
        }
    }
    if !archived_only {
        for (name, entry) in &index {
            if copies.iter().any(|(one, _)| one == name)
                || text(entry, "reviewState") != "approved"
                || !wanted(name)
            {
                continue;
            }
            if own.manifest(&bot.id).contains_key(name) || entry_exists(&skills_root.join(name)) {
                continue;
            }
            if !copy_matches(&library.skill_dir(name), entry) {
                outcomes.push(outcome(
                    &bot.id,
                    name,
                    "skipped",
                    Some("the library copy changed after review".into()),
                ));
                continue;
            }
            if let Err(error) = restore(
                &mut outcomes,
                name,
                &library.skill_dir(name),
                &library_manifest_entry(entry),
            ) {
                outcomes.push(outcome(&bot.id, name, "skipped", Some(error)));
            }
        }
    }
    outcomes
}

/// `runSkillsLibraryRollbackSweep`: a switched-off library puts back only what a migration archived.
pub fn rollback_sweep(
    own: &OwnSkills,
    library: &Library,
    bots: &[SweepBot],
    departments: &Departments,
) -> Value {
    let outcomes: Vec<Value> = bots
        .iter()
        .flat_map(|bot| restore_bot(own, library, bot, departments, true))
        .collect();
    json!({ "ranAt": now_iso(), "outcomes": outcomes })
}

/// `botIdsWithSkillState`.
pub fn bot_ids_with_skill_state(data_dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(data_dir.join("skill-state")) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    ids.sort_by_key(|id| id.encode_utf16().collect::<Vec<_>>());
    ids
}
