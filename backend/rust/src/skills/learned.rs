//! A bot's own learned skills (`skills.ts` and `skill-storage.ts` of pinned Node): a write is staged, then applied as one
//! reviewed revision, so a crash never half-replaces a skill and Undo can put the last reviewed one back.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use super::files::{
    EntryState, directory_state, entry_exists, make_private_dir, sha256_hex, write_json,
};
use super::md::{SKILL_FILE_MAX_BYTES, is_skill_name, parse_skill_md, scan_skill_text};
use super::own::{
    LEARN_SOURCE_PREFIX, OwnSkills, folder_digest, is_reference_path, learned_directory_matches,
    make_one_dir, references_sha256,
};
use super::staged::StagedWrites;
use crate::template_privacy::redact_credentials;

pub const STAGED_SKILL_FILE_MAX_BYTES: usize = 64 * 1024;
const REFERENCE_MAX_BYTES: usize = 32 * 1024;
const MAX_SKILL_REFERENCES: usize = 8;
const MAX_STAGED_SKILLS: usize = 20;
pub const STAGED_GIST_MAX: usize = 240;
pub const REFERENCES_ADVICE: &str = "Keep SKILL.md to the core steps and move detail (long rule lists, examples, lookup tables) into references/<topic>.md files inside the skill — pass them as skill_manage references — then link each one from SKILL.md, for example \"For edge cases, read references/<topic>.md.\"";

pub type File = (String, String);

fn redact(text: &str) -> String {
    redact_credentials(text, &[])
}

/// `formatKb`.
fn kb(bytes: usize) -> String {
    format!("{:.1}KB", bytes as f64 / 1024.0)
}

/// JavaScript `.replace(/\s+/g, " ").trim()`.
pub fn squeeze(text: &str) -> String {
    text.split(crate::js_data::is_whitespace)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn reference_path_error(path: &str) -> String {
    format!(
        "learned skill files must be SKILL.md or references/<topic>.md (lowercase letters, digits, and hyphens), not \"{path}\""
    )
}

/// `referenceLimitError`.
fn reference_limit_error(files: &[File]) -> Option<String> {
    let references: Vec<&File> = files
        .iter()
        .filter(|(path, _)| path != "SKILL.md")
        .collect();
    for (path, content) in &references {
        if !is_reference_path(path) {
            return Some(reference_path_error(path));
        }
        if content.len() > REFERENCE_MAX_BYTES {
            return Some(format!(
                "{path} must be at most {}KB; it is {}. Split it into more references/<topic>.md files.",
                REFERENCE_MAX_BYTES / 1024,
                kb(content.len())
            ));
        }
    }
    let mut paths: Vec<&str> = references.iter().map(|(path, _)| path.as_str()).collect();
    paths.sort_unstable();
    paths.dedup();
    if paths.len() != references.len() {
        return Some("each references/<topic>.md file may appear only once".into());
    }
    if references.len() > MAX_SKILL_REFERENCES {
        return Some(format!(
            "a learned skill may have at most {MAX_SKILL_REFERENCES} references/<topic>.md files; it would have {}. Merge related topics.",
            references.len()
        ));
    }
    None
}

pub struct Prepared {
    pub files: Vec<File>,
    pub name: String,
    pub description: String,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    pub warnings: Vec<String>,
}

/// `preparedLearnedSkill`: SKILL.md first, then its references in path order.
pub fn prepared_learned(files: &[File]) -> Result<Prepared, String> {
    let skill_mds: Vec<&File> = files
        .iter()
        .filter(|(path, _)| path == "SKILL.md")
        .collect();
    if skill_mds.len() != 1
        || files
            .iter()
            .any(|(path, _)| path != "SKILL.md" && path.ends_with("SKILL.md"))
    {
        return Err("learned skills must contain exactly one SKILL.md".into());
    }
    if let Some(error) = reference_limit_error(files) {
        return Err(error);
    }
    let skill_md = &skill_mds[0].1;
    if skill_md.len() as u64 > SKILL_FILE_MAX_BYTES {
        return Err(format!(
            "SKILL.md is larger than {}KB",
            SKILL_FILE_MAX_BYTES / 1024
        ));
    }
    let parsed = parse_skill_md(skill_md)?;
    let mut references: Vec<File> = files
        .iter()
        .filter(|(path, _)| path != "SKILL.md")
        .cloned()
        .collect();
    references.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    let mut warnings: Vec<String> = scan_skill_text(skill_md)
        .into_iter()
        .map(str::to_owned)
        .collect();
    for (path, content) in &references {
        warnings.extend(
            scan_skill_text(content)
                .into_iter()
                .map(|code| format!("{path}:{code}")),
        );
    }
    let mut all = vec![("SKILL.md".to_owned(), skill_md.clone())];
    all.extend(references);
    Ok(Prepared {
        files: all,
        name: parsed.name,
        description: parsed.description,
        license: parsed.license,
        compatibility: parsed.compatibility,
        warnings,
    })
}

fn files_of(value: &Value) -> Vec<File> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|file| {
            (
                file["path"].as_str().unwrap_or_default().to_owned(),
                file["content"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

fn files_json(files: &[File]) -> Value {
    Value::Array(
        files
            .iter()
            .map(|(path, content)| json!({ "path": path, "content": content }))
            .collect(),
    )
}

fn text<'a>(entry: &'a Map<String, Value>, key: &str) -> &'a str {
    entry.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// What a write asks for.
pub struct WriteInput {
    pub action: String,
    pub target_name: Option<String>,
    pub files: Vec<File>,
    pub gist: Option<String>,
    pub source: Option<String>,
    pub keep_references: bool,
}

/// The learned-skill store of one data folder.
pub struct LearnedSkills<'a> {
    pub own: &'a OwnSkills,
    pub staged: &'a StagedWrites,
}

impl LearnedSkills<'_> {
    fn staged_path(&self, bot_id: &str) -> PathBuf {
        self.own.state_dir(bot_id).join("staged.json")
    }

    fn write_staged(&self, bot_id: &str, writes: &Map<String, Value>) -> Result<(), String> {
        write_json(&self.staged_path(bot_id), &json!({ "writes": writes }))
            .map_err(|error| error.to_string())
    }

    /// `stageSkillWrite`.
    pub fn stage(&self, bot_id: &str, input: WriteInput) -> Result<Map<String, Value>, String> {
        if input.action != "create" && input.action != "update" {
            return Err("learned skills support action \"create\" or \"update\"".into());
        }
        let update = input.action == "update";
        let redacted: Vec<File> = input
            .files
            .iter()
            .map(|(path, content)| (path.clone(), redact(content)))
            .collect();
        if let Some((_, content)) = redacted
            .iter()
            .find(|(path, _)| path == "SKILL.md" || path.ends_with("/SKILL.md"))
            && content.len() > STAGED_SKILL_FILE_MAX_BYTES
        {
            let current = if update {
                input
                    .target_name
                    .as_deref()
                    .and_then(|name| self.own.read_file(bot_id, crate::js_data::trim(name)))
                    .map(|text| format!(", the current version is {}", kb(text.len())))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            return Err(format!(
                "learned SKILL.md files must be at most {}KB; this SKILL.md is {}{current}. {REFERENCES_ADVICE}",
                STAGED_SKILL_FILE_MAX_BYTES / 1024,
                kb(content.len())
            ));
        }
        let mut removals: Vec<String> = Vec::new();
        for (path, content) in &redacted {
            if path != "SKILL.md"
                && crate::js_data::trim(content).is_empty()
                && !removals.contains(path)
            {
                removals.push(path.clone());
            }
        }
        for path in &removals {
            if !is_reference_path(path) {
                return Err(reference_path_error(path));
            }
        }
        if !removals.is_empty() && !update {
            return Err(format!(
                "empty reference content removes a file only on update; give {} its content",
                removals[0]
            ));
        }
        let kept: Vec<File> = redacted
            .iter()
            .filter(|(path, _)| path == "SKILL.md" || !removals.contains(path))
            .cloned()
            .collect();
        let mut prepared = prepared_learned(&kept)?;
        let target = input
            .target_name
            .as_deref()
            .map(crate::js_data::trim)
            .unwrap_or_default()
            .to_owned();
        if update && !is_skill_name(&target) {
            return Err(
                "skill_name is required for updates and must be a valid existing skill name".into(),
            );
        }
        if update && prepared.name != target {
            return Err(format!("updated SKILL.md name must remain \"{target}\""));
        }
        let manifest = self.own.manifest(bot_id);
        let existing = manifest
            .get(&prepared.name)
            .and_then(Value::as_object)
            .cloned();
        let name = prepared.name.clone();
        if !update && existing.is_some() {
            return Err(format!(
                "a skill named \"{name}\" already exists: change it with action \"patch\" (or \"update\") and skill_name \"{name}\", or choose a different name for a separate skill"
            ));
        }
        if update {
            let Some(existing) = &existing else {
                return Err(format!(
                    "no imported skill named \"{name}\" — create it instead"
                ));
            };
            if !text(existing, "source").starts_with(LEARN_SOURCE_PREFIX) {
                return Err(format!(
                    "skill \"{name}\" was imported — remove and re-import it instead of rewriting it"
                ));
            }
            if text(existing, "appliedStageId").is_empty() {
                return Err(format!(
                    "skill \"{name}\" predates reviewed updates — remove and learn it again first"
                ));
            }
            if !self.own.intact(bot_id, &name, existing) {
                return Err("stored SKILL.md changed after review — restore or remove it before proposing an update".into());
            }
            if input.keep_references {
                let Some(installed) = self.own.references(bot_id, &name) else {
                    return Err("stored skill references changed after review — restore or remove the skill before proposing an update".into());
                };
                let mut merged: Vec<File> = installed;
                for path in &removals {
                    let Some(at) = merged.iter().position(|(known, _)| known == path) else {
                        return Err(format!(
                            "cannot remove {path}: the skill has no such reference file"
                        ));
                    };
                    merged.remove(at);
                }
                for file in prepared.files.iter().skip(1) {
                    match merged.iter_mut().find(|(known, _)| *known == file.0) {
                        Some(slot) => *slot = file.clone(),
                        None => merged.push(file.clone()),
                    }
                }
                let mut all = vec![prepared.files[0].clone()];
                all.extend(merged);
                prepared = prepared_learned(&all)?;
            }
        }
        let mut writes = self.staged.writes(bot_id);
        let applied: Vec<String> = writes
            .iter()
            .filter(|(id, staged)| {
                let name = staged["name"].as_str().unwrap_or_default();
                manifest
                    .get(name)
                    .and_then(|skill| skill.get("appliedStageId"))
                    .and_then(Value::as_str)
                    == Some(id.as_str())
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in applied {
            writes.shift_remove(&id);
        }
        if writes.len() >= MAX_STAGED_SKILLS {
            return Err(format!(
                "confirm or reject an existing staged skill first (max {MAX_STAGED_SKILLS})"
            ));
        }
        if writes
            .values()
            .any(|staged| staged["name"] == name.as_str())
        {
            return Err(format!(
                "a learned skill named \"{name}\" is already waiting for confirmation"
            ));
        }
        let gist = crate::data::js_slice(
            &squeeze(&redact(
                input.gist.as_deref().unwrap_or(&prepared.description),
            )),
            STAGED_GIST_MAX,
        );
        let source_given = input
            .source
            .as_deref()
            .map(crate::js_data::trim)
            .filter(|source| !source.is_empty());
        let source = redact(
            &source_given.map_or_else(|| format!("{LEARN_SOURCE_PREFIX}{name}"), str::to_owned),
        );
        let sha256 = sha256_hex(prepared.files[0].1.as_bytes());
        let references = references_of(&prepared.files);
        if let Some(existing) = existing.as_ref().filter(|_| update)
            && sha256 == text(existing, "sha256")
            && references.as_deref() == existing.get("referencesSha256").and_then(Value::as_str)
        {
            return Err(format!(
                "skill \"{name}\" already matches the proposed SKILL.md"
            ));
        }
        let mut entry = Map::new();
        entry.insert("id".into(), json!(uuid::Uuid::new_v4().to_string()));
        entry.insert("action".into(), json!(input.action));
        entry.insert("name".into(), json!(name));
        let gist = if gist.is_empty() {
            crate::data::js_slice(&prepared.description, STAGED_GIST_MAX)
        } else {
            gist
        };
        entry.insert("gist".into(), json!(gist));
        entry.insert("source".into(), json!(source));
        entry.insert("files".into(), files_json(&prepared.files));
        entry.insert("sha256".into(), json!(sha256));
        if let Some(references) = &references {
            entry.insert("referencesSha256".into(), json!(references));
        }
        entry.insert("warnings".into(), json!(prepared.warnings));
        entry.insert("skippedFiles".into(), json!([]));
        entry.insert("createdAt".into(), json!(iso_now()));
        if let (true, Some(existing)) = (update, &existing) {
            entry.insert("baseSha256".into(), existing["sha256"].clone());
            entry.insert(
                "baseAppliedStageId".into(),
                existing["appliedStageId"].clone(),
            );
        }
        let id = entry["id"].as_str().unwrap_or_default().to_owned();
        writes.insert(id, Value::Object(entry.clone()));
        self.write_staged(bot_id, &writes)?;
        Ok(entry)
    }

    /// `rejectStagedSkillWrite`: Ok(true) when it had applied already.
    pub fn reject(&self, bot_id: &str, id: &str) -> Result<bool, String> {
        let mut writes = self.staged.writes(bot_id);
        let staged = writes.get(id).cloned();
        let already = self
            .own
            .manifest(bot_id)
            .values()
            .any(|entry| entry.get("appliedStageId").and_then(Value::as_str) == Some(id));
        if staged.is_none() && !already {
            return Err("no such staged skill".into());
        }
        if let Some(staged) = staged
            .as_ref()
            .filter(|staged| staged["action"] == "update" && !already)
        {
            let revision = sha256_hex(id.as_bytes());
            let sha = staged["sha256"].as_str().unwrap_or_default();
            let references = staged.get("referencesSha256").and_then(Value::as_str);
            self.own.remove_revision(bot_id, &revision, sha, references);
            let prepared = self
                .own
                .state_dir(bot_id)
                .join("reviewed-revisions")
                .join(&revision);
            if learned_directory_matches(&prepared, sha, references) {
                let _ = fs::remove_dir_all(prepared);
            }
        }
        writes.shift_remove(id);
        self.write_staged(bot_id, &writes)?;
        Ok(already)
    }

    fn installed_matches(&self, bot_id: &str, name: &str, entry: &Map<String, Value>) -> bool {
        self.own
            .directory(bot_id, name, entry)
            .is_some_and(|directory| {
                learned_directory_matches(
                    &directory,
                    text(entry, "sha256"),
                    entry.get("referencesSha256").and_then(Value::as_str),
                )
            })
    }

    /// `applyStagedSkillWrite`. `expected_references`: Some(None) when the reviewer saw none.
    pub fn apply(
        &self,
        bot_id: &str,
        id: &str,
        expected_sha: Option<&str>,
        expected_references: Option<Option<&str>>,
        on_applied: &mut dyn FnMut(&Value) -> Result<(), String>,
    ) -> Result<Value, String> {
        let references_expected =
            |actual: Option<&str>| expected_references.is_none_or(|expected| expected == actual);
        let mut writes = self.staged.writes(bot_id);
        let Some(staged) = writes.get(id).and_then(Value::as_object).cloned() else {
            let manifest = self.own.manifest(bot_id);
            let Some((name, entry)) = manifest
                .iter()
                .find(|(_, entry)| entry.get("appliedStageId").and_then(Value::as_str) == Some(id))
                .and_then(|(name, entry)| Some((name.clone(), entry.as_object()?.clone())))
            else {
                return Err("no such staged skill".into());
            };
            if expected_sha.is_some_and(|sha| sha != text(&entry, "sha256"))
                || !references_expected(entry.get("referencesSha256").and_then(Value::as_str))
                || !self.installed_matches(bot_id, &name, &entry)
            {
                return Err(
                    "the installed learned skill no longer matches the reviewed content".into(),
                );
            }
            let listing = self.own.listing(bot_id, &name, &entry);
            on_applied(&listing)?;
            self.own.sync_links(bot_id);
            return Ok(listing);
        };
        let prepared = prepared_learned(&files_of(&staged["files"]))?;
        let sha256 = sha256_hex(prepared.files[0].1.as_bytes());
        let references = references_of(&prepared.files);
        if sha256 != text(&staged, "sha256")
            || expected_sha.is_some_and(|sha| sha != sha256)
            || references.as_deref() != staged.get("referencesSha256").and_then(Value::as_str)
            || !references_expected(references.as_deref())
        {
            return Err("the staged skill changed after review — create a new proposal".into());
        }
        let source = text(&staged, "source").to_owned();
        let installed = if staged["action"] == "create" {
            self.install(bot_id, &source, &prepared, id)?
        } else {
            self.update(
                bot_id,
                &source,
                &prepared,
                id,
                text(&staged, "baseSha256"),
                text(&staged, "baseAppliedStageId"),
            )?
        };
        on_applied(&installed)?;
        writes.shift_remove(id);
        self.write_staged(bot_id, &writes)?;
        Ok(installed)
    }

    /// `applySkillWriteWithReceipt`: (listing, settlement pending).
    pub fn apply_with_receipt(
        &self,
        bot_id: &str,
        staged: &Map<String, Value>,
        record: &mut dyn FnMut(&Value) -> Result<(), String>,
    ) -> Result<Value, String> {
        let id = text(staged, "id").to_owned();
        let references = staged.get("referencesSha256").and_then(Value::as_str);
        let mut installed: Option<Value> = None;
        let mut failure: Option<String> = None;
        let result = self.apply(
            bot_id,
            &id,
            Some(text(staged, "sha256")),
            Some(references),
            &mut |skill| {
                installed = Some(skill.clone());
                record(skill).inspect_err(|error| failure = Some(error.clone()))
            },
        );
        match (result, installed, failure) {
            (Ok(result), _, _) => Ok(json!({ "result": result })),
            (Err(_), Some(installed), Some(_)) => Ok(json!({
                "result": installed, "settlementPending": true,
                "message": "Skill change applied. Recording its receipt or cleaning up staging could not finish; do not apply it again.",
            })),
            (Err(error), _, _) => Err(error),
        }
    }

    fn ensure_root(&self, bot_id: &str) -> Option<PathBuf> {
        let root = self.own.skills_dir(bot_id);
        match directory_state(&root) {
            EntryState::Unsafe => return None,
            EntryState::Missing => make_private_dir(&root).ok()?,
            EntryState::Directory => {}
        }
        (directory_state(&root) == EntryState::Directory).then_some(root)
    }

    fn new_entry(
        &self,
        prepared: &Prepared,
        source: &str,
        stage_id: &str,
        enabled: bool,
    ) -> Map<String, Value> {
        let mut entry = Map::new();
        entry.insert("description".into(), json!(prepared.description));
        entry.insert("enabled".into(), json!(enabled));
        entry.insert("source".into(), json!(source));
        entry.insert(
            "sha256".into(),
            json!(sha256_hex(prepared.files[0].1.as_bytes())),
        );
        entry.insert("importedAt".into(), json!(iso_now()));
        if let Some(license) = &prepared.license {
            entry.insert("license".into(), json!(license));
        }
        if let Some(compatibility) = &prepared.compatibility {
            entry.insert("compatibility".into(), json!(compatibility));
        }
        entry.insert("warnings".into(), json!(prepared.warnings));
        entry.insert("skippedFiles".into(), json!([]));
        if let Some(references) = references_of(&prepared.files) {
            entry.insert("referencesSha256".into(), json!(references));
        }
        entry.insert("appliedStageId".into(), json!(stage_id));
        entry
    }

    /// `installPreparedSkill` for a learned skill: on, bound to its stage.
    fn install(
        &self,
        bot_id: &str,
        source: &str,
        prepared: &Prepared,
        stage_id: &str,
    ) -> Result<Value, String> {
        let name = prepared.name.clone();
        let mut manifest = self.own.manifest(bot_id);
        let sha256 = sha256_hex(prepared.files[0].1.as_bytes());
        let references = references_of(&prepared.files);
        if let Some(existing) = manifest.get(&name).and_then(Value::as_object).cloned() {
            if text(&existing, "appliedStageId") == stage_id {
                if text(&existing, "sha256") != sha256
                    || existing.get("referencesSha256").and_then(Value::as_str)
                        != references.as_deref()
                    || !self.installed_matches(bot_id, &name, &existing)
                {
                    return Err(
                        "the installed learned skill no longer matches the reviewed content".into(),
                    );
                }
                self.own.sync_links(bot_id);
                return Ok(self.own.listing(bot_id, &name, &existing));
            }
            return Err(format!(
                "a skill named \"{name}\" is already imported — choose a different name"
            ));
        }
        let entry = self.new_entry(prepared, source, stage_id, true);
        let Some(root) = self.ensure_root(bot_id) else {
            return Err(
                "the workspace skills path must be a real directory, not a symlink or file".into(),
            );
        };
        let target = root.join(&name);
        if entry_exists(&target) {
            if directory_state(&target) != EntryState::Directory {
                return Err(format!(
                    "skill path must be a real directory, not a symlink or file: {name}"
                ));
            }
            if !self.installed_matches(bot_id, &name, &entry) {
                return Err(format!(
                    "skill directory already exists without a matching manifest entry: {name}"
                ));
            }
            manifest.insert(name.clone(), Value::Object(entry.clone()));
            self.own
                .write_manifest(bot_id, &manifest)
                .map_err(|error| format!("skill recovery failed: {error}"))?;
            self.own.sync_links(bot_id);
            return Ok(self.own.listing(bot_id, &name, &entry));
        }
        let committed = {
            let staged = root.join(format!(".install-{name}-{}", uuid::Uuid::new_v4()));
            let outcome = (|| -> Result<(), String> {
                write_folder(&staged, &prepared.files).map_err(|error| error.to_string())?;
                let paths: Vec<String> = prepared
                    .files
                    .iter()
                    .skip(1)
                    .map(|(path, _)| path.clone())
                    .collect();
                let digest = folder_digest(&staged, &paths);
                if directory_state(&root) != EntryState::Directory || entry_exists(&target) {
                    return Err("the workspace skills path changed during installation".into());
                }
                fs::rename(&staged, &target).map_err(|error| error.to_string())?;
                if digest.is_none() {
                    let _ = fs::remove_dir_all(&target);
                    return Err("the stored skill could not be read back".into());
                }
                manifest.insert(name.clone(), Value::Object(entry.clone()));
                if let Err(error) = self.own.write_manifest(bot_id, &manifest) {
                    let _ = fs::remove_dir_all(&target);
                    return Err(error.to_string());
                }
                Ok(())
            })();
            if outcome.is_err() && entry_exists(&staged) {
                let _ = fs::remove_dir_all(&staged);
            }
            outcome
        };
        committed.map_err(|error| format!("skill import was rolled back: {error}"))?;
        self.own.sync_links(bot_id);
        Ok(self.own.listing(bot_id, &name, &entry))
    }

    /// `updatePreparedSkill`.
    fn update(
        &self,
        bot_id: &str,
        source: &str,
        prepared: &Prepared,
        stage_id: &str,
        base_sha: &str,
        base_stage: &str,
    ) -> Result<Value, String> {
        let name = prepared.name.clone();
        let manifest = self.own.manifest(bot_id);
        let sha256 = sha256_hex(prepared.files[0].1.as_bytes());
        let references = references_of(&prepared.files);
        let Some(existing) = manifest.get(&name).and_then(Value::as_object).cloned() else {
            return Err(format!(
                "no imported skill named \"{name}\" — create it instead"
            ));
        };
        if text(&existing, "appliedStageId") == stage_id {
            if text(&existing, "sha256") != sha256
                || existing.get("referencesSha256").and_then(Value::as_str) != references.as_deref()
                || !self.installed_matches(bot_id, &name, &existing)
            {
                return Err(
                    "the installed learned skill no longer matches the reviewed update".into(),
                );
            }
            self.own.sync_links(bot_id);
            return Ok(self.own.listing(bot_id, &name, &existing));
        }
        let still = |entry: &Map<String, Value>| {
            text(entry, "source").starts_with(LEARN_SOURCE_PREFIX)
                && text(entry, "sha256") == base_sha
                && text(entry, "appliedStageId") == base_stage
                && self.installed_matches(bot_id, &name, entry)
        };
        const MOVED: &str =
            "the installed skill changed after this update was proposed — review a fresh update";
        if !still(&existing) {
            return Err(MOVED.into());
        }
        let applied = (|| -> Result<Value, String> {
            let revision = self.publish_revision(
                bot_id,
                stage_id,
                &prepared.files,
                &sha256,
                references.as_deref(),
            )?;
            let mut latest_manifest = self.own.manifest(bot_id);
            let Some(latest) = latest_manifest
                .get(&name)
                .and_then(Value::as_object)
                .cloned()
                .filter(|latest| still(latest))
            else {
                return Err(MOVED.into());
            };
            let mut entry = latest.clone();
            entry.shift_remove("referencesSha256");
            let fresh = self.new_entry(prepared, source, stage_id, false);
            if let Some(references) = &references {
                entry.insert("referencesSha256".into(), json!(references));
            }
            for key in ["description", "source", "sha256", "importedAt"] {
                entry.insert(key.into(), fresh[key].clone());
            }
            for key in ["license", "compatibility"] {
                match fresh.get(key) {
                    Some(value) => entry.insert(key.into(), value.clone()),
                    None => entry.shift_remove(key),
                };
            }
            entry.insert("warnings".into(), fresh["warnings"].clone());
            entry.insert("skippedFiles".into(), json!([]));
            entry.insert("appliedStageId".into(), json!(stage_id));
            entry.insert("storageRevision".into(), json!(revision));
            latest_manifest.insert(name.clone(), Value::Object(entry.clone()));
            self.own
                .write_manifest(bot_id, &latest_manifest)
                .map_err(|error| error.to_string())?;
            self.own.sync_links(bot_id);
            self.retire(bot_id, &name, &latest);
            Ok(self.own.listing(bot_id, &name, &entry))
        })();
        applied.map_err(|error| {
            if error == MOVED {
                return error;
            }
            self.own.sync_links(bot_id);
            format!("skill update was not applied: {error}")
        })
    }

    /// `retireReviewedSkillStorage`.
    fn retire(&self, bot_id: &str, name: &str, entry: &Map<String, Value>) {
        let references = entry.get("referencesSha256").and_then(Value::as_str);
        if let Some(revision) = entry.get("storageRevision").and_then(Value::as_str) {
            self.own
                .remove_revision(bot_id, revision, text(entry, "sha256"), references);
            return;
        }
        let Some(root) = self.own.existing_root(bot_id) else {
            return;
        };
        let directory = root.join(name);
        if directory_state(&directory) == EntryState::Directory
            && learned_directory_matches(&directory, text(entry, "sha256"), references)
        {
            let _ = fs::remove_dir_all(directory);
        }
    }

    /// `publishReviewedRevision`: the whole revision appears in one rename, then the manifest selects it.
    fn publish_revision(
        &self,
        bot_id: &str,
        stage_id: &str,
        files: &[File],
        sha256: &str,
        references: Option<&str>,
    ) -> Result<String, String> {
        let state = self.own.state_dir(bot_id);
        make_private_dir(&state).map_err(|error| error.to_string())?;
        if directory_state(&state) != EntryState::Directory {
            return Err("the protected skill state path is not a real directory".into());
        }
        let prepared_root = state.join("reviewed-revisions");
        match directory_state(&prepared_root) {
            EntryState::Unsafe => {
                return Err("the protected revision path is not a real directory".into());
            }
            EntryState::Missing => {
                make_one_dir(&prepared_root).map_err(|error| error.to_string())?
            }
            EntryState::Directory => {}
        }
        let revision = sha256_hex(stage_id.as_bytes());
        let prepared = prepared_root.join(&revision);
        if !learned_directory_matches(&prepared, sha256, references) {
            if entry_exists(&prepared) {
                if directory_state(&prepared) != EntryState::Directory {
                    return Err("the protected reviewed revision is not a real directory".into());
                }
                fs::remove_dir_all(&prepared).map_err(|error| error.to_string())?;
            }
            let temporary =
                prepared_root.join(format!(".prepare-{revision}-{}", uuid::Uuid::new_v4()));
            let written = (|| -> Result<(), String> {
                make_one_dir(&temporary).map_err(|error| error.to_string())?;
                for (path, content) in files {
                    let full = temporary.join(path);
                    make_private_dir(full.parent().unwrap_or(&temporary))
                        .map_err(|error| error.to_string())?;
                    crate::memory::store::write_atomic(&full, content)
                        .map_err(|error| error.to_string())?;
                }
                if !learned_directory_matches(&temporary, sha256, references) {
                    return Err(
                        "the protected reviewed bytes do not match the approval card".into(),
                    );
                }
                fs::rename(&temporary, &prepared).map_err(|error| error.to_string())
            })();
            if let Err(error) = written {
                let _ = fs::remove_dir_all(&temporary);
                return Err(error);
            }
        }
        let Some(root) = self.ensure_root(bot_id) else {
            return Err(
                "the workspace skills path must be a real directory, not a symlink or file".into(),
            );
        };
        let revisions = root.join(".revisions");
        match directory_state(&revisions) {
            EntryState::Unsafe => {
                return Err("the skill revisions path is not a real directory".into());
            }
            EntryState::Missing => make_one_dir(&revisions).map_err(|error| error.to_string())?,
            EntryState::Directory => {}
        }
        let target = revisions.join(&revision);
        if learned_directory_matches(&target, sha256, references) {
            let _ = fs::remove_dir_all(&prepared);
            return Ok(revision);
        }
        if entry_exists(&target) {
            return Err("the reviewed revision path already exists with different content".into());
        }
        fs::rename(&prepared, &target).map_err(|error| error.to_string())?;
        if !learned_directory_matches(&target, sha256, references) {
            return Err("the reviewed revision changed while it was being published".into());
        }
        Ok(revision)
    }

    /// `undoSkillWrite`: Ok(false) when the skill moved on since.
    pub fn undo(
        &self,
        bot_id: &str,
        staged_id: &str,
        name: &str,
        action: &str,
        previous: Option<(String, String, Vec<File>)>,
    ) -> Result<bool, String> {
        let manifest = self.own.manifest(bot_id);
        let current = manifest.get(name).and_then(Value::as_object).cloned();
        let Some(entry) = current.filter(|entry| {
            text(entry, "appliedStageId") == staged_id
                && self.installed_matches(bot_id, name, entry)
        }) else {
            return Ok(false);
        };
        let _ = entry;
        if action == "create" {
            self.own.remove(bot_id, name)?;
            return Ok(true);
        }
        let Some((skill_md, source, references)) = previous else {
            return Err("This change can't be undone here.".into());
        };
        let mut files = vec![("SKILL.md".to_owned(), skill_md)];
        files.extend(references);
        let staged = self.stage(
            bot_id,
            WriteInput {
                action: "update".into(),
                target_name: Some(name.into()),
                files,
                gist: None,
                source: Some(source),
                keep_references: false,
            },
        )?;
        let id = text(&staged, "id").to_owned();
        let applied = self.apply(
            bot_id,
            &id,
            Some(text(&staged, "sha256")),
            Some(staged.get("referencesSha256").and_then(Value::as_str)),
            &mut |_| Ok(()),
        );
        if let Err(error) = applied {
            let _ = self.reject(bot_id, &id);
            return Err(error);
        }
        Ok(true)
    }
}

fn references_of(files: &[File]) -> Option<String> {
    let bytes: Vec<(String, Vec<u8>)> = files
        .iter()
        .map(|(path, content)| (path.clone(), content.clone().into_bytes()))
        .collect();
    references_sha256(&bytes)
}

/// `writeSkillFolder` for a learned skill's text files.
fn write_folder(folder: &Path, files: &[File]) -> std::io::Result<()> {
    make_one_dir(folder)?;
    for (path, content) in files {
        if super::own::file_path_problem(path) {
            return Err(std::io::Error::other(format!(
                "refusing to write {} outside the skill folder",
                serde_json::to_string(path).unwrap_or_default()
            )));
        }
        let parts: Vec<&str> = path.split('/').collect();
        let mut at = folder.to_path_buf();
        for part in &parts[..parts.len() - 1] {
            at = at.join(part);
            if directory_state(&at) == EntryState::Missing {
                make_one_dir(&at)?;
            }
            if directory_state(&at) != EntryState::Directory {
                return Err(std::io::Error::other(format!(
                    "{path} has no real folder to go in"
                )));
            }
        }
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        std::io::Write::write_all(&mut options.open(folder.join(path))?, content.as_bytes())?;
        #[cfg(unix)]
        fs::set_permissions(
            folder.join(path),
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )?;
    }
    Ok(())
}

/// `new Date().toISOString()`.
pub fn iso_now() -> String {
    let now = jiff::Timestamp::now();
    let ms = now.as_millisecond();
    format!(
        "{}.{:03}Z",
        now.strftime("%Y-%m-%dT%H:%M:%S"),
        ms.rem_euclid(1000)
    )
}
