//! Skills brought in from this computer's other AI tools (`server/imported-skills.ts` of pinned Node): one read-only copy
//! of each in `<data>/imported-skills`, with each bot's switches beside its own skill state.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::files::{
    EntryState, directory_state, entry_exists, read_json, read_no_follow, sha256_hex, write_json,
};
use super::fit::rank;
use super::md::{disables_model_invocation, is_skill_name};

pub const FIT_MAX_SKILLS: usize = 15;
const MAX_DIGEST_DEPTH: usize = 16;
pub const CHANGED_WARNING: &str = "its files changed after it was brought in — bring it in again from Settings → Import & export → Bring things in → From your AI apps";

fn sha_like(value: Option<&Value>) -> bool {
    static SHA: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[a-f0-9]{64}\z").expect("sha256"));
    value
        .and_then(Value::as_str)
        .is_some_and(|text| SHA.is_match(text))
}

fn valid_entry(entry: &Value) -> bool {
    let Some(entry) = entry.as_object() else {
        return false;
    };
    let string = |key: &str| entry.get(key).is_some_and(Value::is_string);
    let optional = |key: &str| entry.get(key).is_none_or(Value::is_string);
    string("description")
        && entry
            .get("source")
            .and_then(Value::as_str)
            .is_some_and(|source| ["claudeCode", "codex", "hermes", "openclaw"].contains(&source))
        && string("root")
        && string("origin")
        && string("label")
        && sha_like(entry.get("sha256"))
        && sha_like(entry.get("filesSha256"))
        && string("importedAt")
        && entry
            .get("warnings")
            .and_then(Value::as_array)
            .is_some_and(|items| items.iter().all(Value::is_string))
        && optional("license")
        && optional("compatibility")
}

#[derive(Clone)]
struct Choices {
    off: Vec<String>,
    on: Map<String, Value>,
    listed: Option<Vec<String>>,
}

fn string_list(value: &Value) -> Option<Vec<String>> {
    value
        .as_array()?
        .iter()
        .map(|item| item.as_str().map(str::to_owned))
        .collect()
}

fn text<'a>(entry: &'a Value, key: &str) -> &'a str {
    entry.get(key).and_then(Value::as_str).unwrap_or_default()
}

pub struct ImportedSkills {
    data_dir: PathBuf,
}

impl ImportedSkills {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    pub fn dir(&self) -> PathBuf {
        self.data_dir.join("imported-skills")
    }

    fn index_path(&self) -> PathBuf {
        self.data_dir
            .join("skill-state")
            .join("imported-skills.json")
    }

    fn choices_path(&self, bot_id: &str) -> PathBuf {
        self.data_dir
            .join("skill-state")
            .join(bot_id)
            .join("imported-skills.json")
    }

    fn removed_path(&self, bot_id: &str) -> PathBuf {
        self.data_dir
            .join("skill-state")
            .join(bot_id)
            .join("imported-skills-removed.json")
    }

    /// `readImportedSkills`: empty when the index cannot be trusted.
    pub fn index(&self) -> Map<String, Value> {
        let Some(Value::Object(parsed)) = read_json(&self.index_path()) else {
            return Map::new();
        };
        if !parsed.values().all(valid_entry) {
            return Map::new();
        }
        parsed
            .into_iter()
            .filter(|(name, _)| is_skill_name(name))
            .map(|(name, entry)| {
                let mut ordered = Map::new();
                for key in [
                    "description",
                    "source",
                    "root",
                    "origin",
                    "label",
                    "sha256",
                    "filesSha256",
                    "importedAt",
                    "warnings",
                    "license",
                    "compatibility",
                ] {
                    if let Some(value) = entry.get(key) {
                        ordered.insert(key.into(), value.clone());
                    }
                }
                (name, Value::Object(ordered))
            })
            .collect()
    }

    fn write_index(&self, index: &Map<String, Value>) -> std::io::Result<()> {
        write_json(&self.index_path(), &Value::Object(index.clone()))
    }

    fn choices(&self, bot_id: &str) -> Choices {
        let parsed = read_json(&self.choices_path(bot_id)).and_then(|value| {
            let off = string_list(value.get("off")?)?;
            let on = match value.get("on") {
                None => Map::new(),
                Some(on) => {
                    let on = on.as_object()?;
                    if !on.values().all(|sha| sha_like(Some(sha))) {
                        return None;
                    }
                    on.clone()
                }
            };
            let listed = match value.get("listed") {
                None => None,
                Some(listed) => Some(string_list(listed)?),
            };
            Some(Choices { off, on, listed })
        });
        parsed.unwrap_or(Choices {
            off: Vec::new(),
            on: Map::new(),
            listed: Some(Vec::new()),
        })
    }

    fn write_choices(&self, bot_id: &str, choices: &Choices) -> std::io::Result<()> {
        let mut out = Map::new();
        out.insert("off".into(), json!(choices.off));
        out.insert("on".into(), Value::Object(choices.on.clone()));
        if let Some(listed) = &choices.listed {
            out.insert("listed".into(), json!(listed));
        }
        write_json(&self.choices_path(bot_id), &Value::Object(out))
    }

    /// `readRemoved`.
    pub fn removed(&self, bot_id: &str) -> Vec<String> {
        read_json(&self.removed_path(bot_id))
            .and_then(|value| match value.get("removed") {
                None => value.is_object().then(Vec::new),
                Some(removed) => string_list(removed),
            })
            .map(|names| {
                names
                    .into_iter()
                    .filter(|name| is_skill_name(name))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn write_removed(&self, bot_id: &str, removed: &[String]) -> std::io::Result<()> {
        let mut names = removed.to_vec();
        names.sort_by_cached_key(|name| name.encode_utf16().collect::<Vec<_>>());
        names.dedup();
        write_json(&self.removed_path(bot_id), &json!({ "removed": names }))
    }

    pub fn switched_off(&self, bot_id: &str) -> Vec<String> {
        self.choices(bot_id)
            .off
            .into_iter()
            .filter(|name| is_skill_name(name))
            .collect()
    }

    /// `importedSkillIntact`.
    pub fn intact(&self, name: &str, entry: &Value) -> bool {
        is_skill_name(name)
            && folder_digest(&self.dir().join(name)).as_deref()
                == entry.get("filesSha256").and_then(Value::as_str)
    }

    fn enabled_for(name: &str, entry: &Value, choices: &Choices) -> bool {
        if choices.off.iter().any(|off| off == name) {
            return false;
        }
        let warnings = entry
            .get("warnings")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        warnings == 0 || choices.on.get(name) == entry.get("filesSha256")
    }

    /// `listedImportedSkills`.
    fn pick<'a>(&self, bot_id: &str, available: &'a [Value], about: &str) -> Vec<&'a Value> {
        let listed = self.choices(bot_id).listed;
        let Some(listed) = listed.filter(|_| available.len() > FIT_MAX_SKILLS) else {
            return available.iter().collect();
        };
        let name = |skill: &Value| skill["name"].as_str().unwrap_or_default().to_owned();
        let mut picked: Vec<String> = available
            .iter()
            .map(name)
            .filter(|skill| listed.contains(skill))
            .collect();
        let room = FIT_MAX_SKILLS.saturating_sub(picked.len());
        let rest: Vec<Value> = available
            .iter()
            .filter(|skill| !picked.contains(&name(skill)))
            .cloned()
            .collect();
        let ranked = rank(
            &rest,
            |skill| skill["name"].as_str().unwrap_or_default(),
            |skill| skill["description"].as_str().unwrap_or_default(),
            about,
        );
        for skill in ranked.into_iter().take(room) {
            picked.push(name(skill));
        }
        available
            .iter()
            .filter(|skill| picked.contains(&name(skill)))
            .collect()
    }

    /// `sourceFolderGone`: the folder it came from no longer holds a SKILL.md, which is only ever asked, never read.
    fn source_gone(entry: &Value) -> bool {
        let origin = text(entry, "origin");
        if origin.is_empty() {
            return true;
        }
        if !fs::metadata(text(entry, "root")).is_ok_and(|meta| meta.is_dir()) {
            return false;
        }
        match fs::metadata(Path::new(origin).join("SKILL.md")) {
            Ok(meta) => !meta.is_file(),
            Err(error) => {
                error.kind() == std::io::ErrorKind::NotFound
                    || error.kind() == std::io::ErrorKind::NotADirectory
            }
        }
    }

    /// `importedSkillListings`: the ones in the bot's list first.
    pub fn listings(&self, bot_id: &str, shadowed: &[String], about: &str) -> Vec<Value> {
        let index = self.index();
        let choices = self.choices(bot_id);
        let removed = self.removed(bot_id);
        let mut names: Vec<&String> = index
            .keys()
            .filter(|name| !shadowed.contains(name) && !removed.contains(name))
            .collect();
        names.sort();
        let mut listings: Vec<Value> = names
            .into_iter()
            .map(|name| {
                let entry = &index[name];
                let intact = self.intact(name, entry);
                let enabled = intact && Self::enabled_for(name, entry, &choices);
                let file = self.dir().join(name).join("SKILL.md");
                let mut out = Map::new();
                out.insert("name".into(), json!(name));
                out.insert("description".into(), entry["description"].clone());
                out.insert("enabled".into(), json!(enabled));
                out.insert("listed".into(), json!(false));
                out.insert("sourceGone".into(), json!(Self::source_gone(entry)));
                if enabled {
                    out.insert("file".into(), json!(file.to_string_lossy()));
                }
                out.insert("editable".into(), json!(false));
                out.insert("source".into(), entry["label"].clone());
                out.insert("sha256".into(), entry["sha256"].clone());
                out.insert("importedAt".into(), entry["importedAt"].clone());
                for key in ["license", "compatibility"] {
                    if let Some(value) = entry
                        .get(key)
                        .filter(|value| value.as_str().is_some_and(|text| !text.is_empty()))
                    {
                        out.insert(key.into(), value.clone());
                    }
                }
                let mut warnings = entry["warnings"].as_array().cloned().unwrap_or_default();
                if !intact {
                    warnings.push(json!(CHANGED_WARNING));
                }
                out.insert("warnings".into(), Value::Array(warnings));
                out.insert("skippedFiles".into(), json!([]));
                out.insert("origin".into(), json!("imported"));
                if intact {
                    let text = read_no_follow(&file, None)
                        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
                    if disables_model_invocation(text.as_deref()) {
                        out.insert("disableModelInvocation".into(), json!(true));
                    }
                }
                Value::Object(out)
            })
            .collect();
        let enabled: Vec<Value> = listings
            .iter()
            .filter(|skill| skill["enabled"] == true)
            .cloned()
            .collect();
        let listed: Vec<String> = self
            .pick(bot_id, &enabled, about)
            .into_iter()
            .filter_map(|skill| skill["name"].as_str().map(str::to_owned))
            .collect();
        for skill in &mut listings {
            let is_listed = skill["name"]
                .as_str()
                .is_some_and(|name| listed.iter().any(|one| one == name));
            skill["listed"] = json!(is_listed);
        }
        let (first, rest): (Vec<Value>, Vec<Value>) = listings
            .into_iter()
            .partition(|skill| skill["listed"] == true);
        first.into_iter().chain(rest).collect()
    }

    /// `readImportedSkillFile`: only while the copy is intact.
    pub fn read_file(&self, name: &str) -> Option<String> {
        let index = self.index();
        let entry = index.get(name)?;
        if !self.intact(name, entry) {
            return None;
        }
        let bytes = read_no_follow(&self.dir().join(name).join("SKILL.md"), None)?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        (sha256_hex(text.as_bytes()) == self::text(entry, "sha256")).then_some(text)
    }

    /// `setImportedSkillEnabled`.
    pub fn set_enabled(
        &self,
        bot_id: &str,
        name: &str,
        enabled: bool,
    ) -> Result<Option<Value>, String> {
        let index = self.index();
        let Some(entry) = index.get(name) else {
            return Err(format!(
                "no skill named \"{name}\" was brought in from this computer"
            ));
        };
        if enabled && !self.intact(name, entry) {
            return Err(format!("\"{name}\" {CHANGED_WARNING}"));
        }
        let choices = self.choices(bot_id);
        let off: Vec<String> = choices
            .off
            .iter()
            .filter(|other| *other != name)
            .cloned()
            .collect();
        let mut on = choices.on.clone();
        on.shift_remove(name);
        let listed: Option<Vec<String>> = choices.listed.as_ref().map(|listed| {
            listed
                .iter()
                .filter(|other| *other != name)
                .cloned()
                .collect()
        });
        let flagged = entry["warnings"]
            .as_array()
            .is_some_and(|warnings| !warnings.is_empty());
        let next = if enabled {
            if flagged {
                on.insert(name.to_owned(), entry["filesSha256"].clone());
            }
            Choices {
                off,
                on,
                listed: listed.map(|mut listed| {
                    listed.push(name.to_owned());
                    listed.sort_by_cached_key(|name| name.encode_utf16().collect::<Vec<_>>());
                    listed
                }),
            }
        } else {
            let mut off = off;
            off.push(name.to_owned());
            off.sort_by_cached_key(|name| name.encode_utf16().collect::<Vec<_>>());
            Choices { off, on, listed }
        };
        self.write_choices(bot_id, &next)
            .map_err(|error| error.to_string())?;
        if enabled {
            let removed = self.removed(bot_id);
            if removed.iter().any(|other| other == name) {
                let kept: Vec<String> = removed.into_iter().filter(|other| other != name).collect();
                self.write_removed(bot_id, &kept)
                    .map_err(|error| error.to_string())?;
            }
        }
        Ok(self
            .listings(bot_id, &[], "")
            .into_iter()
            .find(|skill| skill["name"] == name))
    }

    /// `switchImportedSkillBackOn`.
    pub fn switch_back_on(&self, bot_id: &str, name: &str) {
        let mut choices = self.choices(bot_id);
        if !choices.off.iter().any(|off| off == name) {
            return;
        }
        choices.off.retain(|off| off != name);
        let _ = self.write_choices(bot_id, &choices);
    }

    /// `removeImportedSkillForBot`.
    pub fn remove_for_bot(&self, bot_id: &str, name: &str) -> Result<(), String> {
        if !is_skill_name(name) {
            return Err(format!("invalid skill name \"{name}\""));
        }
        let mut removed = self.removed(bot_id);
        removed.push(name.to_owned());
        self.write_removed(bot_id, &removed)
            .map_err(|error| error.to_string())
    }

    /// `purgeImportedSkill`: only once the folder it came from holds no SKILL.md; that folder is never touched.
    pub fn purge(&self, name: &str) -> Result<(), String> {
        if !is_skill_name(name) {
            return Err(format!("invalid skill name \"{name}\""));
        }
        let mut index = self.index();
        let Some(entry) = index.get(name) else {
            return Err(format!(
                "no skill named \"{name}\" was brought in from this computer"
            ));
        };
        if !Self::source_gone(entry) {
            return Err(format!(
                "\"{name}\" still has its source folder; remove it from this bot instead"
            ));
        }
        if directory_state(&self.dir()) == EntryState::Unsafe {
            return Err(
                "the imported skills folder is a symlink or file; refusing to remove through it"
                    .into(),
            );
        }
        let target = self.dir().join(name);
        let removed = if directory_state(&target) == EntryState::Directory {
            fs::remove_dir_all(&target)
        } else if entry_exists(&target) {
            fs::remove_file(&target)
        } else {
            Ok(())
        };
        if let Err(error) = removed {
            return Err(format!("could not remove the copy of \"{name}\": {error}"));
        }
        index.shift_remove(name);
        self.write_index(&index).map_err(|error| error.to_string())
    }

    /// Native skills a bot has off through this computer's copies: switched off or removed, with the SKILL.md each was
    /// brought in from.
    pub fn denied(&self, bot_id: &str) -> (Vec<String>, Vec<PathBuf>) {
        let mut names = self.switched_off(bot_id);
        for name in self.removed(bot_id) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        let index = self.index();
        let origins = names
            .iter()
            .filter_map(|name| {
                index
                    .get(name)
                    .map(|entry| Path::new(text(entry, "origin")).join("SKILL.md"))
            })
            .collect();
        (names, origins)
    }
}

/// `folderDigest`: every entry below `dir`, each file with its executable bit and content; None when anything there is
/// not a plain file or folder.
fn folder_digest(dir: &Path) -> Option<String> {
    if !fs::symlink_metadata(dir).ok()?.is_dir() {
        return None;
    }
    let mut hash = String::new();
    fn walk(folder: &Path, prefix: &str, depth: usize, hash: &mut String) -> Option<()> {
        if depth > MAX_DIGEST_DEPTH {
            return None;
        }
        let mut names: Vec<String> = fs::read_dir(folder)
            .ok()?
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort_by_cached_key(|name| name.encode_utf16().collect::<Vec<_>>());
        for name in names {
            let full = folder.join(&name);
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            let meta = fs::symlink_metadata(&full).ok()?;
            if meta.is_dir() {
                hash.push_str(&format!("d {path}\n"));
                walk(&full, &path, depth + 1, hash)?;
            } else if meta.is_file() {
                #[cfg(unix)]
                let executable =
                    std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o100 != 0;
                #[cfg(not(unix))]
                let executable = false;
                let bytes = read_no_follow(&full, None)?;
                hash.push_str(&format!(
                    "f {} {path} {}\n",
                    if executable { "x" } else { "-" },
                    sha256_hex(&bytes)
                ));
            } else {
                return None;
            }
        }
        Some(())
    }
    walk(dir, "", 0, &mut hash)?;
    Some(sha256_hex(hash.as_bytes()))
}
