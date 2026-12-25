//! The shared skills library (`skill-library.ts`, `department-skills.ts`, `skill-rename-recovery.ts` and
//! `skill-usage.ts` of pinned Node): skills kept once in `<data>/skills-library` and given to bots by assignment, to
//! every bot, or to a department, each bot able to take one off its own list.
//!
//! Security invariant: the index is the commit point. Bytes are written before the index names them and moved to the
//! write-once archive before the index forgets them, so a crash leaves unreferenced bytes, never a dangling entry; a
//! rename keeps a recovery record until every place the old name was written has moved.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::files::{entry_exists, read_no_follow, sha256_hex};
use super::folder::{FolderFile, write_folder};
use super::md::{SKILL_FILE_MAX_BYTES, disables_model_invocation, is_skill_name, parse_skill_md};
use super::own::folder_digest;

pub const DEPARTMENT_SKILLS_FILE: &str = "department-skills.json";
const DESCRIPTION_HISTORY_MS: f64 = 30.0 * 24.0 * 60.0 * 60.0 * 1000.0;
const MAX_RECOVERY_BYTES: u64 = 16 * 1024 * 1024;
const CHANGED_WARNING: &str = "stored skill files changed after review — enablement is blocked";

fn hex(value: &Value, len: usize) -> bool {
    value.as_str().is_some_and(|text| {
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

fn tag(value: &Value) -> bool {
    static TAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[a-z0-9][a-z0-9-]{0,23}\z").expect("tag"));
    value.as_str().is_some_and(|text| TAG.is_match(text))
}

fn js_length(value: &Value) -> usize {
    value.as_str().map_or(0, crate::data::js_len)
}

fn check(object: &Map<String, Value>, key: &str, valid: impl Fn(&Value) -> bool) -> Option<Value> {
    object.get(key).filter(|value| valid(value)).cloned()
}

type Check = dyn Fn(&Value) -> bool;

/// JSON text, which keeps key order where `Value`'s equality does not.
fn text_of(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// `skillLibraryEntrySchema`: the entry in the schema's key order, unknown keys dropped; None when it does not parse.
fn normalize_entry(entry: &Value) -> Option<Value> {
    let object = entry.as_object()?;
    let mut out = Map::new();
    for key in ["name", "description", "source"] {
        out.insert(key.into(), check(object, key, Value::is_string)?);
    }
    out.insert(
        "sha256".into(),
        check(object, "sha256", |value| hex(value, 64))?,
    );
    out.insert(
        "importedAt".into(),
        check(object, "importedAt", Value::is_string)?,
    );
    out.insert(
        "reviewState".into(),
        check(object, "reviewState", |value| {
            matches!(value.as_str(), Some("approved" | "disabled"))
        })?,
    );
    let optional: [(&str, &Check); 4] = [
        ("everyBot", &Value::is_boolean),
        ("license", &Value::is_string),
        ("compatibility", &Value::is_string),
        ("tags", &|value: &Value| {
            value
                .as_array()
                .is_some_and(|tags| tags.len() <= 8 && tags.iter().all(tag))
        }),
    ];
    for (key, valid) in optional {
        if let Some(value) = object.get(key) {
            if !valid(value) {
                return None;
            }
            out.insert(key.into(), value.clone());
        }
    }
    out.insert("warnings".into(), check(object, "warnings", strings)?);
    out.insert(
        "skippedFiles".into(),
        check(object, "skippedFiles", strings)?,
    );
    if let Some(package) = object.get("package") {
        let package = package.as_object()?;
        let sized = |low: usize, high: usize| {
            move |value: &Value| value.is_string() && (low..=high).contains(&js_length(value))
        };
        let mut kept = Map::new();
        kept.insert(
            "installId".into(),
            check(package, "installId", |value| hex(value, 32))?,
        );
        kept.insert("key".into(), check(package, "key", sized(1, 64))?);
        kept.insert("release".into(), check(package, "release", sized(1, 40))?);
        kept.insert("r".into(), check(package, "r", |value| hex(value, 64))?);
        kept.insert("w".into(), check(package, "w", |value| hex(value, 64))?);
        if let Some(via) = package.get("via") {
            if via != "preset" {
                return None;
            }
            kept.insert("via".into(), via.clone());
        }
        out.insert("package".into(), Value::Object(kept));
    }
    if let Some(files) = object.get("files") {
        if !strings(files) || files.as_array()?.len() > super::folder::FOLDER_FILES {
            return None;
        }
        out.insert("files".into(), files.clone());
    }
    if let Some(digest) = object.get("filesSha256") {
        if !hex(digest, 64) {
            return None;
        }
        out.insert("filesSha256".into(), digest.clone());
    }
    if let Some(github) = object.get("github") {
        let github = github.as_object()?;
        let mut kept = Map::new();
        for key in ["owner", "repo", "ref"] {
            kept.insert(
                key.into(),
                check(github, key, |value| {
                    value.is_string() && js_length(value) >= 1
                })?,
            );
        }
        kept.insert(
            "commit".into(),
            check(github, "commit", |value| hex(value, 40))?,
        );
        kept.insert("path".into(), check(github, "path", Value::is_string)?);
        out.insert("github".into(), Value::Object(kept));
    }
    if let Some(history) = object.get("descriptionHistory") {
        let mut kept = Vec::new();
        for change in history.as_array()? {
            let change = change.as_object()?;
            let description = check(change, "description", Value::is_string)?;
            let until = check(change, "until", |value| {
                value.as_f64().is_some_and(f64::is_finite)
            })?;
            kept.push(json!({ "description": description, "until": until }));
        }
        out.insert("descriptionHistory".into(), Value::Array(kept));
    }
    Some(Value::Object(out))
}

fn text<'a>(entry: &'a Value, key: &str) -> &'a str {
    entry[key].as_str().unwrap_or_default()
}

/// A bot as the library resolves it: its department decides department skills.
#[derive(Clone, Default)]
pub struct LibraryBot {
    pub id: String,
    pub section: Option<String>,
}

/// Why a bot has a library skill.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Grant {
    Assigned,
    EveryBot,
    Department,
}

impl Grant {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Assigned => "assigned",
            Self::EveryBot => "everyBot",
            Self::Department => "department",
        }
    }
}

/// `sectionContextKey`.
pub fn section_key(section: Option<&str>) -> String {
    crate::js_data::trim(section.unwrap_or_default()).to_owned()
}

/// One read of which departments pass which library skills on (`readDepartmentSkills`): a file that cannot be read
/// grants nothing.
pub struct Departments {
    assignments: Map<String, Value>,
    /// Each department's stable key, by name, in the departments' order (`departmentKeys`).
    keys: Vec<(String, String)>,
}

impl Departments {
    pub fn for_section(&self, section: Option<&str>) -> Vec<String> {
        let name = section_key(section);
        self.keys
            .iter()
            .find(|(department, _)| *department == name)
            .and_then(|(_, key)| self.assignments.get(key))
            .and_then(Value::as_array)
            .map(|names| {
                names
                    .iter()
                    .filter_map(|name| name.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn with_skill(&self, skill: &str) -> Vec<String> {
        self.keys
            .iter()
            .filter(|(_, key)| {
                self.assignments
                    .get(key)
                    .and_then(Value::as_array)
                    .is_some_and(|names| names.iter().any(|name| name == skill))
            })
            .map(|(name, _)| name.clone())
            .collect()
    }
}

/// `parseDepartmentAssignments`.
fn parse_assignments(value: &Value) -> Option<Map<String, Value>> {
    let object = value.as_object()?;
    object
        .values()
        .all(|names| {
            names.as_array().is_some_and(|names| {
                names
                    .iter()
                    .all(|name| name.as_str().is_some_and(is_skill_name))
            })
        })
        .then(|| object.clone())
}

/// The departments as the workspace keeps them: each one's name and stable key, the names, and a key for a department
/// that has none yet (`ensureSectionMemoryKey`, which writes the departments file).
pub trait DepartmentSource {
    fn department_keys(&self) -> Vec<(String, String)>;
    /// None when the departments can't be read.
    fn sections(&self) -> Option<Vec<String>>;
    fn ensure_department_key(&self, name: &str) -> bool;
}

/// The bot does not have that library skill.
#[derive(Debug)]
pub struct NotGranted;

/// A bot whose assignments a rename moves: `created_at` tells one bot from another of the same id.
pub struct RenameBot {
    pub id: String,
    pub created_at: Option<f64>,
    pub assigned_skills: Option<Vec<String>>,
}

pub struct Library {
    root: PathBuf,
    data_dir: PathBuf,
}

fn read_optional(path: &Path) -> Result<Option<String>, String> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |since| since.as_millis() as f64)
}

fn iso(ms: f64) -> String {
    let Ok(at) = jiff::Timestamp::from_millisecond(ms as i64) else {
        return String::new();
    };
    format!(
        "{}.{:03}Z",
        at.strftime("%Y-%m-%dT%H:%M:%S"),
        (ms as i64).rem_euclid(1000)
    )
}

fn bot_id_ok(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub(crate) fn pretty(value: &Value) -> String {
    format!(
        "{}\n",
        serde_json::to_string_pretty(value).unwrap_or_default()
    )
}

pub(crate) fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        super::files::make_private_dir(parent)?;
    }
    crate::memory::store::write_atomic(path, text)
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

/// What `installLibrarySkill` stores.
#[derive(Default)]
pub struct Install {
    pub name: String,
    pub description: Option<String>,
    pub instructions: String,
    pub source: String,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    pub tags: Option<Vec<String>>,
    pub warnings: Vec<String>,
    pub approved: bool,
    pub files: Vec<FolderFile>,
    pub skipped_files: Vec<String>,
    pub package: Option<Value>,
}

impl Library {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            root: data_dir.join("skills-library"),
            data_dir,
        }
    }

    /// A store in the library's format under a root of its own.
    pub(super) fn at(root: PathBuf, data_dir: PathBuf) -> Self {
        Self { root, data_dir }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn skill_dir(&self, name: &str) -> PathBuf {
        self.root.join("skills").join(name)
    }

    fn recovery_path(&self) -> PathBuf {
        self.root.join("rename-recovery").join("intent.json")
    }

    /// `checkPath`: no part of `path` under `base` is a link, and only its last part may be a file.
    fn check_path(base: &Path, path: &Path) -> Result<(), String> {
        let unsafe_path = || "unsafe rename recovery path".to_owned();
        let relative = path.strip_prefix(base).map_err(|_| unsafe_path())?;
        let parts: Vec<_> = relative.components().collect();
        if parts.is_empty() {
            return Err(unsafe_path());
        }
        let look = |at: &Path, last: bool| -> Result<(), String> {
            match fs::symlink_metadata(at) {
                Ok(meta)
                    if meta.file_type().is_symlink()
                        || (if last {
                            !meta.is_file()
                        } else {
                            !meta.is_dir()
                        }) =>
                {
                    Err(unsafe_path())
                }
                Ok(_) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error.to_string()),
            }
        };
        let mut current = base.to_path_buf();
        look(&current, false)?;
        for (index, part) in parts.iter().enumerate() {
            current = current.join(part);
            look(&current, index == parts.len() - 1)?;
        }
        Ok(())
    }

    /// `skillRenameRecoveryPending`.
    pub fn recovery_pending(&self) -> bool {
        if Self::check_path(&self.root, &self.recovery_path()).is_err() {
            return true;
        }
        !matches!(fs::symlink_metadata(self.recovery_path()), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    }

    /// `readSkillLibraryIndexState`: a missing index is an empty library; an unreadable one is not.
    pub fn index_state(&self, recovering: bool) -> Result<Map<String, Value>, String> {
        if !recovering && self.recovery_pending() {
            return Err("skill rename recovery is unresolved".into());
        }
        let unreadable = || "the skills library index could not be read".to_owned();
        let bytes = match fs::read(self.root.join("index.json")) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
            Err(_) => return Err(unreadable()),
        };
        let parsed: Value = crate::json_input::from_slice(&bytes).map_err(|_| unreadable())?;
        let invalid = || "the skills library index is invalid".to_owned();
        let object = parsed.as_object().ok_or_else(invalid)?;
        let mut index = Map::new();
        for (name, entry) in object {
            index.insert(name.clone(), normalize_entry(entry).ok_or_else(invalid)?);
        }
        Ok(index)
    }

    /// `readSkillLibraryIndex`.
    pub fn index(&self) -> Map<String, Value> {
        self.index_state(false).unwrap_or_default()
    }

    fn write_index(&self, index: &Map<String, Value>) -> std::io::Result<()> {
        write_private(
            &self.root.join("index.json"),
            &pretty(&Value::Object(index.clone())),
        )
    }

    fn skill_md(&self, name: &str) -> Option<String> {
        fs::read(self.skill_dir(name).join("SKILL.md"))
            .ok()
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    }

    /// `libraryContentMatches`.
    pub fn intact(&self, entry: &Value) -> bool {
        let name = text(entry, "name");
        let Some(skill_md) = self.skill_md(name) else {
            return false;
        };
        if sha256_hex(skill_md.as_bytes()) != text(entry, "sha256") {
            return false;
        }
        match entry.get("filesSha256").and_then(Value::as_str) {
            None => true,
            Some(expected) => {
                let files: Vec<String> = entry["files"]
                    .as_array()
                    .map(|files| {
                        files
                            .iter()
                            .filter_map(|file| file.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                folder_digest(&self.skill_dir(name), &files).as_deref() == Some(expected)
            }
        }
    }

    /// `librarySkillListing`.
    pub fn listing(&self, entry: &Value) -> Value {
        let intact = self.intact(entry);
        let skill_md = if intact {
            self.skill_md(text(entry, "name"))
        } else {
            None
        };
        let mut out = Map::new();
        out.insert("name".into(), entry["name"].clone());
        out.insert("description".into(), entry["description"].clone());
        out.insert(
            "enabled".into(),
            json!(entry["reviewState"] == "approved" && intact),
        );
        out.insert("everyBot".into(), json!(entry["everyBot"] == true));
        out.insert("editable".into(), json!(false));
        out.insert("source".into(), entry["source"].clone());
        out.insert("sha256".into(), entry["sha256"].clone());
        out.insert("importedAt".into(), entry["importedAt"].clone());
        for key in ["license", "compatibility"] {
            if entry[key].as_str().is_some_and(|value| !value.is_empty()) {
                out.insert(key.into(), entry[key].clone());
            }
        }
        out.insert(
            "tags".into(),
            entry.get("tags").cloned().unwrap_or(json!([])),
        );
        let mut warnings = entry["warnings"].as_array().cloned().unwrap_or_default();
        if !intact {
            warnings.push(json!(CHANGED_WARNING));
        }
        out.insert("warnings".into(), Value::Array(warnings));
        out.insert("skippedFiles".into(), entry["skippedFiles"].clone());
        for key in ["files", "github"] {
            if let Some(value) = entry.get(key) {
                out.insert(key.into(), value.clone());
            }
        }
        if disables_model_invocation(skill_md.as_deref()) {
            out.insert("disableModelInvocation".into(), json!(true));
        }
        Value::Object(out)
    }

    /// `listLibrarySkills`.
    pub fn list(&self) -> Vec<Value> {
        if self.recovery_pending() {
            return Vec::new();
        }
        let mut listed: Vec<Value> = self
            .index()
            .values()
            .map(|entry| self.listing(entry))
            .collect();
        listed.sort_by(|a, b| text(a, "name").cmp(text(b, "name")));
        listed
    }

    /// `readLibrarySkillFile`.
    pub fn read_file(&self, name: &str) -> Option<String> {
        if self.recovery_pending() || !is_skill_name(name) {
            return None;
        }
        let entry = self.index().get(name)?.clone();
        let skill_md = self.skill_md(name)?;
        (sha256_hex(skill_md.as_bytes()) == text(&entry, "sha256")).then_some(skill_md)
    }

    /// The files beside SKILL.md, read from the copy that still matches its record.
    pub fn read_files(&self, name: &str) -> Option<Vec<(String, Vec<u8>)>> {
        let entry = self.index().get(name)?.clone();
        if !self.intact(&entry) {
            return None;
        }
        entry["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|path| {
                read_no_follow(&self.skill_dir(name).join(path), None)
                    .map(|bytes| (path.to_owned(), bytes))
            })
            .collect()
    }

    fn opt_out_path(&self, bot_id: &str) -> Option<PathBuf> {
        bot_id_ok(bot_id).then(|| {
            self.data_dir
                .join("skill-state")
                .join(bot_id)
                .join("library-opt-out.json")
        })
    }

    /// `librarySkillOptOuts`: a list that can't be read counts as none.
    pub fn opt_outs(&self, bot_id: &str) -> Vec<String> {
        let Some(bytes) = self
            .opt_out_path(bot_id)
            .and_then(|path| fs::read(path).ok())
        else {
            return Vec::new();
        };
        match crate::json_input::from_slice::<Value>(&bytes) {
            Ok(Value::Array(names)) if names.iter().all(Value::is_string) => {
                let mut kept: Vec<String> = Vec::new();
                for name in names
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|name| is_skill_name(name))
                {
                    if !kept.iter().any(|seen| seen == name) {
                        kept.push(name.to_owned());
                    }
                }
                kept
            }
            _ => Vec::new(),
        }
    }

    /// `setLibrarySkillOptOut`.
    pub fn set_opt_out(&self, bot_id: &str, name: &str, opted_out: bool) {
        if !is_skill_name(name) {
            return;
        }
        let Some(path) = self.opt_out_path(bot_id) else {
            return;
        };
        let mut names = self.opt_outs(bot_id);
        if names.iter().any(|seen| seen == name) == opted_out {
            return;
        }
        if opted_out {
            names.push(name.to_owned());
        } else {
            names.retain(|seen| seen != name);
        }
        names.sort_by_key(|name| name.encode_utf16().collect::<Vec<_>>());
        let _ = write_private(&path, &pretty(&json!(names)));
    }

    /// `libraryChiefChoices`: what a Chief of Staff turned on or off for this bot.
    pub fn chief_choices(&self, bot_id: &str) -> Vec<(String, bool)> {
        let path = self
            .opt_out_path(bot_id)
            .map(|path| path.with_file_name("library-chief.json"));
        let Some(Value::Object(choices)) = path
            .and_then(|path| fs::read(path).ok())
            .and_then(|bytes| crate::json_input::from_slice::<Value>(&bytes).ok())
        else {
            return Vec::new();
        };
        if !choices.values().all(Value::is_boolean) {
            return Vec::new();
        }
        choices
            .into_iter()
            .filter(|(name, _)| is_skill_name(name))
            .map(|(name, on)| (name, on == true))
            .collect()
    }

    /// `readDepartmentSkills`.
    pub fn departments(&self, source: &dyn DepartmentSource) -> Departments {
        let assignments = fs::read(self.root.join(DEPARTMENT_SKILLS_FILE))
            .ok()
            .and_then(|bytes| crate::json_input::from_slice::<Value>(&bytes).ok())
            .and_then(|value| parse_assignments(&value))
            .unwrap_or_default();
        Departments {
            assignments,
            keys: source.department_keys(),
        }
    }

    /// `libraryGrantFor`: an explicit assignment wins over the bot's own opt-out, and both over a Chief's choice; every
    /// bot and the bot's department pass a skill on unless one of those says otherwise.
    pub fn grant_for(
        &self,
        bot: &LibraryBot,
        assigned: &[String],
        departments: &Departments,
    ) -> impl Fn(&Value) -> Option<Grant> + use<> {
        let explicit = assigned.to_vec();
        let opted_out = self.opt_outs(&bot.id);
        let chief = self.chief_choices(&bot.id);
        let department = departments.for_section(bot.section.as_deref());
        move |skill: &Value| {
            let name = text(skill, "name");
            if explicit.iter().any(|one| one == name) {
                return Some(Grant::Assigned);
            }
            if opted_out.iter().any(|one| one == name) {
                return None;
            }
            if let Some((_, on)) = chief.iter().find(|(one, _)| one == name) {
                return on.then_some(Grant::Assigned);
            }
            if skill["everyBot"] == true {
                return Some(Grant::EveryBot);
            }
            department
                .iter()
                .any(|one| one == name)
                .then_some(Grant::Department)
        }
    }

    /// `librarySkillsForBot`: library skills this bot has, each with why.
    pub fn skills_for_bot(
        &self,
        bot: &LibraryBot,
        assigned: &[String],
        owned: &[String],
        source: &dyn DepartmentSource,
    ) -> Vec<Value> {
        let grant = self.grant_for(bot, assigned, &self.departments(source));
        let mut out: Vec<Value> = self
            .index()
            .values()
            .filter(|entry| !owned.iter().any(|name| name == text(entry, "name")))
            .filter_map(|entry| {
                let via = grant(entry)?;
                let mut listing = self.listing(entry);
                listing["via"] = json!(via.as_str());
                Some(listing)
            })
            .collect();
        out.sort_by(|a, b| text(a, "name").cmp(text(b, "name")));
        out
    }

    /// `unassignLibrarySkill`: drops one bot's assignment; a skill it has from every bot or its department is opted out
    /// here so the others keep it. Err when the bot doesn't have it; Ok(Some(names)) when its assignments change.
    pub fn unassign(
        &self,
        bot: &LibraryBot,
        name: &str,
        assigned: Option<&[String]>,
        source: &dyn DepartmentSource,
    ) -> Result<Option<Vec<String>>, NotGranted> {
        if !is_skill_name(name) {
            return Err(NotGranted);
        }
        let listing = self
            .list()
            .into_iter()
            .find(|skill| skill["name"] == name)
            .ok_or(NotGranted)?;
        let grant = self.grant_for(bot, assigned.unwrap_or_default(), &self.departments(source));
        if grant(&listing).is_none() {
            return Err(NotGranted);
        }
        self.set_opt_out(&bot.id, name, true);
        Ok(assigned
            .filter(|names| names.iter().any(|one| one == name))
            .map(|names| names.iter().filter(|one| *one != name).cloned().collect()))
    }

    /// `setLibrarySkillDepartments`: gives `name` to exactly these departments. Err(None) when there is no such skill.
    pub fn set_departments(
        &self,
        name: &str,
        departments: &[String],
        source: &dyn DepartmentSource,
    ) -> Result<Vec<String>, Option<String>> {
        if !self.index().contains_key(name) {
            return Err(None);
        }
        let path = self.root.join(DEPARTMENT_SKILLS_FILE);
        let current = match fs::read(&path) {
            Ok(bytes) => crate::json_input::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|value| parse_assignments(&value))
                .ok_or_else(|| Some("the department skills file is invalid".to_owned()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Map::new(),
            Err(_) => return Err(Some("the department skills file could not be read".into())),
        };
        let mut wanted: Vec<String> = Vec::new();
        for department in departments {
            let key = section_key(Some(department));
            if !wanted.contains(&key) {
                wanted.push(key);
            }
        }
        let unreadable = || Some("the departments could not be read".to_owned());
        let sections = source.sections().ok_or_else(unreadable)?;
        let unknown: Vec<String> = wanted
            .iter()
            .filter(|name| !sections.contains(name))
            .map(|name| {
                if name.is_empty() {
                    "(none)".to_owned()
                } else {
                    name.clone()
                }
            })
            .collect();
        if !unknown.is_empty() {
            return Err(Some(format!("no such department: {}", unknown.join(", "))));
        }
        for department in &wanted {
            if !source.ensure_department_key(department) {
                return Err(unreadable());
            }
        }
        let known = source.department_keys();
        let mut next = Map::new();
        for (department, key) in &known {
            let mut names: Vec<String> = current
                .get(key)
                .and_then(Value::as_array)
                .map(|names| {
                    names
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|one| *one != name)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            if wanted.contains(department) {
                names.push(name.to_owned());
            }
            if !names.is_empty() {
                next.insert(key.clone(), json!(sorted_unique(names)));
            }
        }
        write_private(&path, &pretty(&Value::Object(next)))
            .map_err(|error| Some(error.to_string()))?;
        Ok(known
            .into_iter()
            .map(|(department, _)| department)
            .filter(|department| wanted.contains(department))
            .collect())
    }

    /// `setLibrarySkillEveryBot`.
    pub fn set_every_bot(&self, name: &str, every_bot: bool) -> Result<Value, String> {
        if !is_skill_name(name) {
            return Err("invalid skill name".into());
        }
        let mut index = self.index_state(false)?;
        let Some(object) = index.get_mut(name).and_then(Value::as_object_mut) else {
            return Err(format!("no library skill named \"{name}\""));
        };
        if every_bot {
            object.insert("everyBot".into(), json!(true));
        } else {
            object.shift_remove("everyBot");
        }
        let entry = Value::Object(object.clone());
        self.write_index(&index)
            .map_err(|error| error.to_string())?;
        Ok(self.listing(&entry))
    }

    /// `setLibrarySkillReviewState`.
    pub fn set_review_state(&self, name: &str, approved: bool) -> Result<Value, String> {
        if !is_skill_name(name) {
            return Err("invalid skill name".into());
        }
        let mut index = self.index_state(false)?;
        let Some(mut entry) = index.get(name).cloned() else {
            return Err(format!("no library skill named \"{name}\""));
        };
        if approved && !self.intact(&entry) {
            return Err(
                "stored skill files changed after review — the library entry cannot be approved"
                    .into(),
            );
        }
        entry["reviewState"] = json!(if approved { "approved" } else { "disabled" });
        index.insert(name.to_owned(), entry.clone());
        self.write_index(&index)
            .map_err(|error| error.to_string())?;
        Ok(self.listing(&entry))
    }

    fn move_unreferenced(&self, directory: &Path, name: &str) -> std::io::Result<()> {
        let archive = self.root.join("archive").join("unreferenced");
        fs::create_dir_all(&archive)?;
        fs::rename(
            directory,
            archive.join(format!("{name}.{}", uuid::Uuid::new_v4())),
        )
    }

    /// `storeLibraryFolder`: written beside the library and renamed into place.
    fn store_folder(
        &self,
        name: &str,
        skill_md: &str,
        files: &[FolderFile],
    ) -> Result<String, String> {
        let directory = self.skill_dir(name);
        let staged = self
            .root
            .join("skills")
            .join(format!(".install-{name}-{}", uuid::Uuid::new_v4()));
        let stored = (|| -> Result<String, String> {
            fs::create_dir_all(self.root.join("skills")).map_err(|error| error.to_string())?;
            write_folder(&staged, skill_md.as_bytes(), files).map_err(|error| error.to_string())?;
            let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
            let digest = folder_digest(&staged, &paths)
                .ok_or("the stored skill folder could not be read back")?;
            if entry_exists(&directory) {
                self.move_unreferenced(&directory, name)
                    .map_err(|error| error.to_string())?;
            }
            fs::rename(&staged, &directory).map_err(|error| error.to_string())?;
            Ok(digest)
        })();
        stored.map_err(|error| {
            let _ = fs::remove_dir_all(&staged);
            format!("the skill could not be stored: {error}")
        })
    }

    /// `installLibrarySkill`.
    pub fn install(&self, input: Install) -> Result<Value, String> {
        if !is_skill_name(&input.name) {
            return Err("invalid skill name".into());
        }
        if input.instructions.len() as u64 > SKILL_FILE_MAX_BYTES {
            return Err(format!(
                "SKILL.md is larger than {}KB",
                SKILL_FILE_MAX_BYTES / 1024
            ));
        }
        let parsed = parse_skill_md(&input.instructions)?;
        if parsed.name != input.name {
            return Err(format!(
                "the skill is named \"{}\", not \"{}\"",
                parsed.name, input.name
            ));
        }
        let sha256 = sha256_hex(input.instructions.as_bytes());
        let mut index = self.index_state(false)?;
        if let Some(existing) = index.get(&input.name) {
            if text(existing, "sha256") == sha256 {
                return Ok(self.listing(existing));
            }
            return Err(format!(
                "a skill named \"{}\" is already in the library — choose a different name",
                input.name
            ));
        }
        let tags = input
            .tags
            .clone()
            .filter(|tags| !tags.is_empty())
            .or(parsed.tags.clone());
        let description = input
            .description
            .as_deref()
            .map(crate::js_data::trim)
            .filter(|description| !description.is_empty())
            .map_or(parsed.description.clone(), str::to_owned);
        let mut entry = Map::new();
        entry.insert("name".into(), json!(input.name));
        entry.insert("description".into(), json!(description));
        entry.insert("source".into(), json!(input.source));
        entry.insert("sha256".into(), json!(sha256));
        entry.insert("importedAt".into(), json!(iso(now_ms())));
        entry.insert(
            "reviewState".into(),
            json!(if input.approved {
                "approved"
            } else {
                "disabled"
            }),
        );
        for (key, value) in [
            ("license", &input.license),
            ("compatibility", &input.compatibility),
        ] {
            if let Some(value) = value.as_ref().filter(|value| !value.is_empty()) {
                entry.insert(key.into(), json!(value));
            }
        }
        if let Some(tags) = tags.filter(|tags| !tags.is_empty()) {
            entry.insert("tags".into(), json!(tags));
        }
        entry.insert("warnings".into(), json!(input.warnings));
        entry.insert("skippedFiles".into(), json!(input.skipped_files));
        if let Some(package) = input.package.clone().filter(Value::is_object) {
            entry.insert("package".into(), package);
        }
        if input.files.is_empty() {
            let directory = self.skill_dir(&input.name);
            fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
            crate::memory::store::write_atomic(&directory.join("SKILL.md"), &input.instructions)
                .map_err(|error| error.to_string())?;
        } else {
            let digest = self.store_folder(&input.name, &input.instructions, &input.files)?;
            let paths: Vec<String> = input.files.iter().map(|file| file.path.clone()).collect();
            entry.insert("files".into(), json!(paths));
            entry.insert("filesSha256".into(), json!(digest));
        }
        let entry = Value::Object(entry);
        index.insert(input.name.clone(), entry.clone());
        self.write_index(&index)
            .map_err(|error| error.to_string())?;
        Ok(self.listing(&entry))
    }

    /// `updateLibrarySkill`: applied only while the stored bytes still match `expect`; Ok(None) when they don't.
    pub fn update(
        &self,
        name: &str,
        instructions: &str,
        expect: &str,
        source: Option<&str>,
    ) -> Result<Option<Value>, String> {
        if !is_skill_name(name) {
            return Err("invalid skill name".into());
        }
        if instructions.len() as u64 > SKILL_FILE_MAX_BYTES {
            return Err(format!(
                "SKILL.md is larger than {}KB",
                SKILL_FILE_MAX_BYTES / 1024
            ));
        }
        let parsed = parse_skill_md(instructions)?;
        if parsed.name != name {
            return Err(format!(
                "the skill is named \"{}\", not \"{name}\"",
                parsed.name
            ));
        }
        let mut index = self.index_state(false)?;
        let Some(entry) = index
            .get(name)
            .cloned()
            .filter(|entry| text(entry, "sha256") == expect && self.intact(entry))
        else {
            return Ok(None);
        };
        let now = now_ms();
        let mut history: Vec<Value> = entry
            .get("descriptionHistory")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if parsed.description != text(&entry, "description") {
            history.push(json!({ "description": entry["description"], "until": now as u64 }));
        }
        history.retain(|change| {
            now - change["until"].as_f64().unwrap_or(0.0) < DESCRIPTION_HISTORY_MS
        });
        let mut next = entry.as_object().cloned().unwrap_or_default();
        next.insert("description".into(), json!(parsed.description));
        next.insert("sha256".into(), json!(sha256_hex(instructions.as_bytes())));
        next.insert("importedAt".into(), json!(iso(now)));
        if history.is_empty() {
            next.shift_remove("descriptionHistory");
        } else {
            next.insert("descriptionHistory".into(), Value::Array(history));
        }
        if let Some(source) = source.filter(|source| !source.is_empty()) {
            next.insert("source".into(), json!(source));
        }
        match parsed.tags.filter(|tags| !tags.is_empty()) {
            Some(tags) => {
                next.insert("tags".into(), json!(tags));
            }
            None => {
                next.shift_remove("tags");
            }
        }
        crate::memory::store::write_atomic(&self.skill_dir(name).join("SKILL.md"), instructions)
            .map_err(|error| error.to_string())?;
        let next = Value::Object(next);
        index.insert(name.to_owned(), next.clone());
        self.write_index(&index)
            .map_err(|error| error.to_string())?;
        Ok(Some(self.listing(&next)))
    }

    /// `retireLibrarySkill`: the bytes move to the write-once archive before the entry goes. Ok(false) when stale.
    pub fn retire(&self, name: &str, expect: &str) -> Result<bool, String> {
        if !is_skill_name(name) {
            return Err("invalid skill name".into());
        }
        let mut index = self.index_state(false)?;
        if !index
            .get(name)
            .is_some_and(|entry| text(entry, "sha256") == expect && self.intact(entry))
        {
            return Ok(false);
        }
        let directory = self.skill_dir(name);
        let retired = self.root.join("archive").join("retired");
        let base = retired.join(format!("{name}.{expect}"));
        let mut destination = base.clone();
        let moved = (|| -> std::io::Result<()> {
            fs::create_dir_all(&retired)?;
            let mut suffix = 1;
            while destination.exists() {
                destination = PathBuf::from(format!("{}.{suffix}", base.display()));
                suffix += 1;
            }
            fs::rename(&directory, &destination)
        })();
        if let Err(error) = moved {
            return Err(format!("could not archive the library copy: {error}"));
        }
        index.shift_remove(name);
        if let Err(error) = self.write_index(&index) {
            let _ = fs::rename(&destination, &directory);
            return Err(format!(
                "could not update the skills library index: {error}"
            ));
        }
        Ok(true)
    }

    /// The usage file when it parses (`readUsageState`).
    fn usage_state(&self) -> Option<Map<String, Value>> {
        let file = match fs::read(self.root.join("usage.json")) {
            Ok(bytes) => crate::json_input::from_slice::<Value>(&bytes).ok()?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Some(Map::from_iter([
                    ("version".to_owned(), json!(1)),
                    ("skills".to_owned(), json!({})),
                ]));
            }
            Err(_) => return None,
        };
        let file = file.as_object()?;
        let skills = file.get("skills")?.as_object()?;
        let valid = |record: &Value| {
            record["uses"].as_u64().is_some()
                && record.get("lastUsedAt").is_none_or(Value::is_number)
                && record
                    .get("lastBotId")
                    .is_none_or(|id| id.is_string() && js_length(id) <= 200)
        };
        if file.get("version") != Some(&json!(1)) || !skills.values().all(valid) {
            return None;
        }
        let mut kept = Map::new();
        kept.insert("version".into(), json!(1));
        let records: Map<String, Value> = skills
            .iter()
            .map(|(name, record)| {
                let mut out = Map::new();
                out.insert("uses".into(), record["uses"].clone());
                for key in ["lastUsedAt", "lastBotId"] {
                    if let Some(value) = record.get(key) {
                        out.insert(key.into(), value.clone());
                    }
                }
                (name.clone(), Value::Object(out))
            })
            .collect();
        kept.insert("skills".into(), Value::Object(records));
        Some(kept)
    }

    /// `skillUsageFor`.
    pub fn usage(&self) -> Map<String, Value> {
        let Some(state) = self.usage_state() else {
            return Map::new();
        };
        state["skills"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, record)| {
                let mut out = Map::new();
                out.insert("uses".into(), record["uses"].clone());
                for key in ["lastUsedAt", "lastBotId"] {
                    if record.get(key).is_some_and(|value| match value {
                        Value::Number(n) => n.as_f64() != Some(0.0),
                        Value::String(text) => !text.is_empty(),
                        _ => false,
                    }) {
                        out.insert(key.into(), record[key].clone());
                    }
                }
                (name.clone(), Value::Object(out))
            })
            .collect()
    }

    /// `renameSkillUsage`.
    pub fn rename_usage(&self, from: &str, to: &str) {
        if from == to || !is_skill_name(to) {
            return;
        }
        let Some(mut state) = self.usage_state() else {
            return;
        };
        let Some(skills) = state.get_mut("skills").and_then(Value::as_object_mut) else {
            return;
        };
        let Some(record) = skills.shift_remove(from) else {
            return;
        };
        skills.insert(to.to_owned(), record);
        let _ = write_private(
            &self.root.join("usage.json"),
            &pretty(&Value::Object(state)),
        );
    }
}

const REFERENCE_FILES: [&str; 6] = [
    "pending-assignments.json",
    "shared-assignments.json",
    "share-notes.json",
    "skill-burger-savers.json",
    DEPARTMENT_SKILLS_FILE,
    "library-opt-out.json",
];

fn moved_list(names: &[Value], from: &str, to: &str) -> Option<Vec<String>> {
    if !names.iter().all(Value::is_string) || !names.iter().any(|name| name == from) {
        return None;
    }
    Some(sorted_unique(
        names
            .iter()
            .filter_map(Value::as_str)
            .map(|name| if name == from { to } else { name }.to_owned()),
    ))
}

fn move_in_lists(value: &mut Map<String, Value>, from: &str, to: &str) -> bool {
    let mut changed = false;
    for entry in value.values_mut() {
        if let Some(moved) = entry
            .as_array()
            .and_then(|names| moved_list(names, from, to))
        {
            *entry = json!(moved);
            changed = true;
        }
    }
    changed
}

fn move_key(record: &mut Map<String, Value>, from: &str, to: &str) -> bool {
    let Some(moved) = record.get(from).cloned() else {
        return false;
    };
    if !record.contains_key(to) {
        record.insert(to.to_owned(), moved);
    }
    record.shift_remove(from);
    true
}

/// `renamedReferenceText`.
fn renamed_reference(
    file: &str,
    before: Option<&str>,
    from: &str,
    to: &str,
) -> Result<Option<String>, String> {
    let Some(before) = before else {
        return Ok(None);
    };
    let value: Value =
        crate::json_input::from_slice(before.as_bytes()).map_err(|_| json_parse_error(before))?;
    let mut after = before.to_owned();
    if file == "library-opt-out.json" {
        let names = value
            .as_array()
            .filter(|names| names.iter().all(Value::is_string))
            .ok_or("invalid library opt-outs")?;
        if let Some(moved) = moved_list(names, from, to) {
            after = pretty(&json!(moved));
        }
    } else if file == DEPARTMENT_SKILLS_FILE {
        let mut assignments = parse_assignments(&value).ok_or("invalid department skills")?;
        if move_in_lists(&mut assignments, from, to) {
            after = pretty(&Value::Object(assignments));
        }
    } else {
        let Value::Object(mut record) = value else {
            return Err("invalid library references".into());
        };
        let changed = match file {
            "pending-assignments.json" => move_in_lists(&mut record, from, to),
            "shared-assignments.json" => {
                let mut changed = false;
                for skills in record.values_mut() {
                    if let Some(skills) = skills.as_object_mut() {
                        changed = move_key(skills, from, to) || changed;
                    }
                }
                changed
            }
            "skill-burger-savers.json" => move_key(&mut record, from, to),
            _ => {
                let mut changed = false;
                for notes in record.values_mut() {
                    if let Some(notes) = notes.as_object_mut() {
                        changed = move_in_lists(notes, from, to) || changed;
                    }
                }
                changed
            }
        };
        if changed {
            after = pretty(&Value::Object(record));
        }
    }
    Ok(Some(after))
}

/// `renamedSkillMd`: the name line in the frontmatter and the first Markdown heading, when the heading names the skill.
fn renamed_skill_md(raw: &str, from: &str, to: &str) -> Result<String, String> {
    static FRONTMATTER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A---\r?\n((?s:.*?))\r?\n---").expect("frontmatter"));
    static NAME_LINE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^([ \t]*name[ \t]*:[ \t]*)([^\r\n]*)").expect("name line")
    });
    static HEADING: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^(#[ \t]+)([^\r\n]+?)[ \t]*$").expect("heading"));
    static GAPS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s_-]+").expect("gaps"));
    let found = FRONTMATTER
        .captures(raw)
        .ok_or("the stored SKILL.md has no YAML frontmatter")?;
    let fields = found.get(1).expect("fields");
    let line = NAME_LINE
        .captures(fields.as_str())
        .ok_or("the stored SKILL.md has no name line")?;
    let whole = line.get(0).expect("line");
    let renamed_fields = format!(
        "{}{}{to}{}",
        &fields.as_str()[..whole.start()],
        &line[1],
        &fields.as_str()[whole.end()..]
    );
    let with_frontmatter = format!(
        "{}{renamed_fields}{}",
        &raw[..fields.start()],
        &raw[fields.end()..]
    );
    let body_start =
        found.get(0).expect("block").end() + renamed_fields.len() - fields.as_str().len();
    let normalized = |text: &str| -> String {
        GAPS.replace_all(&crate::js_data::trim(text).to_lowercase(), "-")
            .chars()
            .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-')
            .collect()
    };
    let body = &with_frontmatter[body_start..];
    let body = match HEADING.captures(body) {
        Some(heading) if normalized(&heading[2]) == normalized(from) => {
            let whole = heading.get(0).expect("heading");
            format!(
                "{}{}{to}{}",
                &body[..whole.start()],
                &heading[1],
                &body[whole.end()..]
            )
        }
        _ => body.to_owned(),
    };
    Ok(format!("{}{body}", &with_frontmatter[..body_start]))
}

type Patch<'a> = &'a dyn Fn(&str, Vec<String>);

impl Library {
    fn reference_files(&self) -> Result<Vec<(String, Option<String>, PathBuf)>, String> {
        let mut out: Vec<(String, Option<String>, PathBuf)> = REFERENCE_FILES[..5]
            .iter()
            .map(|file| (file.to_string(), None, self.root.join(file)))
            .collect();
        match fs::read_dir(self.data_dir.join("skill-state")) {
            Ok(entries) => {
                let mut bots: Vec<String> = entries
                    .flatten()
                    .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect();
                bots.sort();
                for bot in bots {
                    let path = self
                        .data_dir
                        .join("skill-state")
                        .join(&bot)
                        .join("library-opt-out.json");
                    out.push(("library-opt-out.json".into(), Some(bot), path));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
        Ok(out)
    }

    fn snapshot_references(&self, from: &str, to: &str) -> Result<Vec<Value>, String> {
        self.reference_files()?
            .into_iter()
            .map(|(file, bot, path)| {
                let before = read_optional(&path)?;
                let after = renamed_reference(&file, before.as_deref(), from, to)?;
                let mut record = Map::new();
                record.insert("file".into(), json!(file));
                if let Some(bot) = bot {
                    record.insert("botId".into(), json!(bot));
                }
                record.insert("before".into(), json!(before));
                record.insert("after".into(), json!(after));
                Ok(Value::Object(record))
            })
            .collect()
    }

    fn reference_path(&self, file: &Value) -> Result<PathBuf, String> {
        let name = text(file, "file");
        let (base, path) = match file.get("botId").and_then(Value::as_str) {
            None => (self.root.clone(), self.root.join(name)),
            Some(bot) => (
                self.data_dir.clone(),
                self.data_dir.join("skill-state").join(bot).join(name),
            ),
        };
        Self::check_path(&base, &path)?;
        Ok(path)
    }

    /// `recoverySchema`.
    fn valid_recovery(value: &Value) -> Option<()> {
        let object = value.as_object()?;
        let keys = [
            "version",
            "from",
            "to",
            "beforeIdentity",
            "afterIdentity",
            "references",
            "assignments",
        ];
        if !object.keys().all(|key| keys.contains(&key.as_str()))
            || object.get("version") != Some(&json!(1))
        {
            return None;
        }
        let from = object
            .get("from")?
            .as_str()
            .filter(|name| is_skill_name(name))?;
        let to = object
            .get("to")?
            .as_str()
            .filter(|name| is_skill_name(name))?;
        object.get("beforeIdentity")?.as_str()?;
        object.get("afterIdentity")?.as_str()?;
        let mut seen: Vec<String> = Vec::new();
        for file in object.get("references")?.as_array()? {
            let file = file.as_object()?;
            if !file
                .keys()
                .all(|key| ["file", "botId", "before", "after"].contains(&key.as_str()))
            {
                return None;
            }
            let name = file
                .get("file")?
                .as_str()
                .filter(|name| REFERENCE_FILES.contains(name))?;
            let bot = match file.get("botId") {
                None => None,
                Some(bot) => Some(
                    bot.as_str()
                        .filter(|bot| bot_id_ok(bot) && bot.len() <= 256)?,
                ),
            };
            if (name == "library-opt-out.json") != bot.is_some() {
                return None;
            }
            for key in ["before", "after"] {
                let value = file.get(key)?;
                if !value.is_null() && !value.is_string() {
                    return None;
                }
            }
            let id = format!("{}/{name}", bot.unwrap_or_default());
            if seen.contains(&id) {
                return None;
            }
            seen.push(id);
        }
        let mut ids: Vec<&str> = Vec::new();
        for bot in object.get("assignments")?.as_array()? {
            let bot = bot.as_object()?;
            if !bot
                .keys()
                .all(|key| ["id", "createdAt", "before", "after"].contains(&key.as_str()))
            {
                return None;
            }
            let id = bot
                .get("id")?
                .as_str()
                .filter(|id| bot_id_ok(id) && id.len() <= 256)?;
            if ids.contains(&id) {
                return None;
            }
            ids.push(id);
            if bot
                .get("createdAt")
                .is_some_and(|at| !at.as_f64().is_some_and(f64::is_finite))
            {
                return None;
            }
            let before: Vec<String> = bot
                .get("before")?
                .as_array()?
                .iter()
                .map(|name| name.as_str().map(str::to_owned))
                .collect::<Option<_>>()?;
            if !before.iter().any(|name| name == from) {
                return None;
            }
            let expected = sorted_unique(
                before
                    .iter()
                    .map(|name| if name == from { to } else { name.as_str() }.to_owned()),
            );
            if text_of(bot.get("after")?) != text_of(&json!(expected)) {
                return None;
            }
        }
        (from != to).then_some(())
    }

    fn write_recovery(&self, record: &Value) -> Result<(), String> {
        Self::valid_recovery(record).ok_or("invalid skill rename recovery record")?;
        Self::check_path(&self.root, &self.recovery_path())?;
        if self.recovery_pending() {
            return Err("an earlier skill rename needs recovery".into());
        }
        let text = format!("{record}\n");
        if text.len() as u64 > MAX_RECOVERY_BYTES {
            return Err("skill rename recovery record is too large".into());
        }
        write_private(&self.recovery_path(), &text).map_err(|error| error.to_string())
    }

    /// `recoverLibrarySkillRename`: replays a pending rename to whichever side the index committed. Ok(true) when a
    /// record was replayed; Err((why, saved)) where `saved` says the files and bots already moved.
    pub fn recover_rename(
        &self,
        bots: Option<&[RenameBot]>,
        patch: Option<Patch>,
    ) -> Result<bool, (String, bool)> {
        if !self.recovery_pending() {
            return Ok(false);
        }
        let mut saved = false;
        let outcome = (|| -> Result<(), String> {
            Self::check_path(&self.root, &self.recovery_path())?;
            let size = fs::symlink_metadata(self.recovery_path())
                .map_err(|error| error.to_string())?
                .len();
            if size > MAX_RECOVERY_BYTES {
                return Err("skill rename recovery record is too large".into());
            }
            let bytes = fs::read(self.recovery_path()).map_err(|error| error.to_string())?;
            let record: Value =
                crate::json_input::from_slice(&bytes).map_err(|error| error.to_string())?;
            Self::valid_recovery(&record).ok_or("invalid skill rename recovery record")?;
            let (from, to) = (text(&record, "from"), text(&record, "to"));
            let references = record["references"].as_array().cloned().unwrap_or_default();
            for file in &references {
                let after =
                    renamed_reference(text(file, "file"), file["before"].as_str(), from, to)?;
                if after.as_deref() != file["after"].as_str() {
                    return Err("invalid rename reference transition".into());
                }
            }
            let state = self.index_state(true)?;
            let (before, after) = (state.get(from), state.get(to));
            let side = if before.is_some_and(|entry| {
                after.is_none()
                    && text_of(entry) == text(&record, "beforeIdentity")
                    && self.intact(entry)
            }) {
                "before"
            } else if after.is_some_and(|entry| {
                before.is_none()
                    && text_of(entry) == text(&record, "afterIdentity")
                    && self.intact(entry)
            }) {
                "after"
            } else {
                return Err("committed skill identity changed since the recovery record".into());
            };
            let mut files = Vec::new();
            for file in &references {
                let path = self.reference_path(file)?;
                let current = read_optional(&path)?;
                if current.as_deref() != file["before"].as_str()
                    && current.as_deref() != file["after"].as_str()
                {
                    return Err("rename references changed since the recovery record".into());
                }
                files.push((path, file[side].as_str().map(str::to_owned), current));
            }
            let changes = record["assignments"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if !changes.is_empty() && (bots.is_none() || patch.is_none()) {
                return Err("bot assignments are required to recover the rename".into());
            }
            let mut assignments = Vec::new();
            for change in &changes {
                let Some(bot) =
                    bots.and_then(|bots| bots.iter().find(|bot| bot.id == text(change, "id")))
                else {
                    continue;
                };
                if bot.created_at != change.get("createdAt").and_then(Value::as_f64) {
                    return Err("bot identity changed since the recovery record".into());
                }
                let current = text_of(&json!(bot.assigned_skills.clone().unwrap_or_default()));
                if current != text_of(&change["before"]) && current != text_of(&change["after"]) {
                    return Err("bot assignments changed since the recovery record".into());
                }
                let names: Vec<String> = change[side]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|name| name.as_str().map(str::to_owned))
                    .collect();
                assignments.push((bot.id.clone(), names));
            }
            for (path, wanted, current) in files {
                if current == wanted {
                    continue;
                }
                match wanted {
                    None => {
                        let _ = fs::remove_file(&path);
                    }
                    Some(text) => write_private(&path, &text).map_err(|error| error.to_string())?,
                }
            }
            if let Some(patch) = patch {
                for (id, names) in assignments {
                    patch(&id, names);
                }
            }
            saved = true;
            fs::remove_file(self.recovery_path()).map_err(|error| error.to_string())
        })();
        outcome.map(|()| true).map_err(|error| {
            (
                format!("skill rename recovery is unresolved: {error}"),
                saved,
            )
        })
    }

    /// `renameLibrarySkill`: a rename that keeps the bytes, files, review state and every place the old name was
    /// recorded. `bots` is None when the roster could not be read. Ok(None) when the copy changed since it was read.
    pub fn rename(
        &self,
        from: &str,
        to: &str,
        expect: &str,
        bots: Option<&[RenameBot]>,
        patch: Patch,
    ) -> Result<Option<Value>, String> {
        let Some(bots) = bots else {
            return Err(
                "the bot roster could not be read, so the skill cannot be renamed yet".into(),
            );
        };
        let recover = || self.recover_rename(Some(bots), Some(patch));
        recover().map_err(|(error, _)| error)?;
        if !is_skill_name(from) {
            return Err("invalid skill name".into());
        }
        if !is_skill_name(to) {
            return Err(format!(
                "\"{to}\" is not a valid skill name (lowercase letters, numbers and hyphens, at most 64)"
            ));
        }
        if from == to {
            return Err("the new name is the same as the old one".into());
        }
        let index = self.index_state(false)?;
        let Some(entry) = index.get(from).cloned().filter(|entry| {
            text(entry, "name") == from && text(entry, "sha256") == expect && self.intact(entry)
        }) else {
            return Ok(None);
        };
        if index.contains_key(to) {
            return Err(format!(
                "a skill named \"{to}\" is already in the library — choose a different name"
            ));
        }
        let from_dir = self.skill_dir(from);
        let to_dir = self.skill_dir(to);
        if entry_exists(&to_dir) {
            self.move_unreferenced(&to_dir, to).map_err(|error| {
                format!("a folder named \"{to}\" could not be moved aside: {error}")
            })?;
        }
        let next_text = self
            .skill_md(from)
            .ok_or_else(|| "the stored SKILL.md could not be read".to_owned())
            .and_then(|raw| renamed_skill_md(&raw, from, to))
            .map_err(|error| format!("the stored SKILL.md could not be rewritten: {error}"))?;
        let mut next = entry.clone();
        next["name"] = json!(to);
        next["sha256"] = json!(sha256_hex(next_text.as_bytes()));
        let staged = self
            .root
            .join("skills")
            .join(format!(".rename-{to}-{}", uuid::Uuid::new_v4()));
        if let Err(error) = copy_folder(&from_dir, &staged) {
            let _ = fs::remove_dir_all(&staged);
            return Err(format!("the skill folder could not be copied: {error}"));
        }
        let placed = (|| -> Result<(), String> {
            crate::memory::store::write_atomic(&staged.join("SKILL.md"), &next_text)
                .map_err(|error| error.to_string())?;
            if entry_exists(&to_dir) {
                return Err(format!("a folder named \"{to}\" is already in the library"));
            }
            fs::rename(&staged, &to_dir).map_err(|error| error.to_string())
        })();
        if let Err(error) = placed {
            let _ = fs::remove_dir_all(&staged);
            return Err(format!("the skill folder could not be renamed: {error}"));
        }
        let references = match self.snapshot_references(from, to) {
            Ok(references) => references,
            Err(error) => {
                let _ = fs::remove_dir_all(&to_dir);
                return Err(format!(
                    "the references to the old name could not be read: {error}"
                ));
            }
        };
        let mut next_index = index.clone();
        next_index.shift_remove(from);
        next_index.insert(to.to_owned(), next.clone());
        let assignments: Vec<Value> = bots
            .iter()
            .filter(|bot| {
                bot.assigned_skills
                    .as_ref()
                    .is_some_and(|names| names.iter().any(|name| name == from))
            })
            .map(|bot| {
                let before = bot.assigned_skills.clone().unwrap_or_default();
                let after = sorted_unique(
                    before
                        .iter()
                        .map(|name| if name == from { to } else { name.as_str() }.to_owned()),
                );
                let mut record = Map::new();
                record.insert("id".into(), json!(bot.id));
                if let Some(at) = bot.created_at {
                    record.insert("createdAt".into(), json!(at));
                }
                record.insert("before".into(), json!(before));
                record.insert("after".into(), json!(after));
                Value::Object(record)
            })
            .collect();
        let record = json!({
            "version": 1, "from": from, "to": to, "beforeIdentity": entry.to_string(), "afterIdentity": next.to_string(),
            "references": references, "assignments": assignments,
        });
        let committed = self.write_recovery(&record).and_then(|()| {
            self.write_index(&next_index)
                .map_err(|error| error.to_string())
        });
        if let Err(error) = committed {
            let recovered = recover();
            if self
                .index_state(true)
                .is_ok_and(|index| !index.contains_key(to))
            {
                let _ = fs::remove_dir_all(&to_dir);
            }
            if let Err((error, _)) = recovered {
                return Err(error);
            }
            return Err(format!(
                "could not update the skills library index: {error}"
            ));
        }
        let archive_source = || {
            let _ = self.move_unreferenced(&from_dir, from);
        };
        if let Err((error, saved)) = recover() {
            if saved {
                return Err(error);
            }
            let _ = self.write_index(&index);
            let restored = self.index_state(true).is_ok_and(|kept| {
                !kept.contains_key(to)
                    && kept.get(from).map(Value::to_string) == Some(entry.to_string())
            });
            if !restored {
                return match recover() {
                    Ok(_) => {
                        archive_source();
                        Ok(Some(self.listing(&next)))
                    }
                    Err((error, _)) => Err(error),
                };
            }
            recover().map_err(|(error, _)| error)?;
            let _ = fs::remove_dir_all(&to_dir);
            return Err(format!(
                "the rename could not be completed: {}",
                error.trim_start_matches("skill rename recovery is unresolved: ")
            ));
        }
        archive_source();
        Ok(Some(self.listing(&next)))
    }
}

/// `cpSync(from, to, { recursive: true, errorOnExist: true, force: false })`.
pub(crate) fn copy_folder(from: &Path, to: &Path) -> std::io::Result<()> {
    if entry_exists(to) {
        return Err(std::io::Error::other("the destination exists"));
    }
    fs::create_dir(to)?;
    fs::set_permissions(to, fs::metadata(from)?.permissions())?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_folder(&entry.path(), &target)?;
        } else if kind.is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(fs::read_link(entry.path())?, &target)?;
        } else {
            let bytes = read_no_follow(&entry.path(), None)
                .ok_or_else(|| std::io::Error::other("unreadable file"))?;
            fs::write(&target, bytes)?;
            fs::set_permissions(&target, entry.metadata()?.permissions())?;
        }
    }
    Ok(())
}

/// `JSON.parse`'s error message in V8 (Node 26) for text that does not parse, so a refusal quotes it as pinned Node does.
fn json_parse_error(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut parser = V8Json {
        chars: &chars,
        at: 0,
    };
    let failure = match parser.value().and_then(|()| {
        parser.space();
        if parser.at < chars.len() {
            Err(Failure::After)
        } else {
            Ok(())
        }
    }) {
        Ok(()) => return String::new(),
        Err(failure) => failure,
    };
    let at = parser.at;
    let place = || {
        let line = chars[..at].iter().filter(|c| **c == '\n').count() + 1;
        let column = at
            - chars[..at]
                .iter()
                .rposition(|c| *c == '\n')
                .map_or(0, |newline| newline + 1)
            + 1;
        format!("in JSON at position {at} (line {line} column {column})")
    };
    match failure {
        Failure::End => "Unexpected end of JSON input".into(),
        Failure::After => format!("Unexpected non-whitespace character after JSON {}", place()),
        Failure::PropertyName => format!("Expected property name or '}}' {}", place()),
        Failure::Colon => format!("Expected ':' after property name {}", place()),
        Failure::CommaBrace => format!("Expected ',' or '}}' after property value {}", place()),
        Failure::CommaBracket => format!("Expected ',' or ']' after array element {}", place()),
        Failure::Unterminated => format!("Unterminated string {}", place()),
        Failure::Token => {
            let token = chars[at];
            let whole: String = chars.iter().collect();
            if chars.len() < 21 {
                format!("Unexpected token '{token}', \"{whole}\" is not valid JSON")
            } else {
                let start = at.saturating_sub(10);
                let end = (at + 10).min(chars.len());
                let context: String = chars[start..end].iter().collect();
                let before = if start > 0 { "..." } else { "" };
                let after = if end < chars.len() { "..." } else { "" };
                format!(
                    "Unexpected token '{token}', {before}\"{context}\"{after} is not valid JSON"
                )
            }
        }
    }
}

enum Failure {
    End,
    After,
    PropertyName,
    Colon,
    CommaBrace,
    CommaBracket,
    Unterminated,
    Token,
}

struct V8Json<'a> {
    chars: &'a [char],
    at: usize,
}

impl V8Json<'_> {
    fn space(&mut self) {
        while self
            .chars
            .get(self.at)
            .is_some_and(|c| matches!(c, ' ' | '\t' | '\n' | '\r'))
        {
            self.at += 1;
        }
    }

    fn peek(&self) -> Result<char, Failure> {
        self.chars.get(self.at).copied().ok_or(Failure::End)
    }

    fn word(&mut self, word: &str) -> Result<(), Failure> {
        for expected in word.chars() {
            if self.peek()? != expected {
                return Err(Failure::Token);
            }
            self.at += 1;
        }
        Ok(())
    }

    fn string(&mut self) -> Result<(), Failure> {
        self.at += 1;
        loop {
            let c = self
                .chars
                .get(self.at)
                .copied()
                .ok_or(Failure::Unterminated)?;
            match c {
                '"' => {
                    self.at += 1;
                    return Ok(());
                }
                '\\' => self.at += 2,
                c if (c as u32) < 0x20 => return Err(Failure::Token),
                _ => self.at += 1,
            }
        }
    }

    fn number(&mut self) -> Result<(), Failure> {
        if self.peek()? == '-' {
            self.at += 1;
        }
        let digits = |parser: &mut Self| {
            let start = parser.at;
            while parser
                .chars
                .get(parser.at)
                .is_some_and(char::is_ascii_digit)
            {
                parser.at += 1;
            }
            parser.at > start
        };
        if !digits(self) {
            return Err(if self.at >= self.chars.len() {
                Failure::End
            } else {
                Failure::Token
            });
        }
        if self.chars.get(self.at) == Some(&'.') {
            self.at += 1;
            if !digits(self) {
                return Err(if self.at >= self.chars.len() {
                    Failure::End
                } else {
                    Failure::Token
                });
            }
        }
        if matches!(self.chars.get(self.at), Some('e' | 'E')) {
            self.at += 1;
            if matches!(self.chars.get(self.at), Some('+' | '-')) {
                self.at += 1;
            }
            if !digits(self) {
                return Err(if self.at >= self.chars.len() {
                    Failure::End
                } else {
                    Failure::Token
                });
            }
        }
        Ok(())
    }

    fn value(&mut self) -> Result<(), Failure> {
        self.space();
        match self.peek()? {
            '{' => {
                self.at += 1;
                self.space();
                if self.peek()? == '}' {
                    self.at += 1;
                    return Ok(());
                }
                loop {
                    self.space();
                    if self.peek()? != '"' {
                        return Err(Failure::PropertyName);
                    }
                    self.string()?;
                    self.space();
                    if self.peek()? != ':' {
                        return Err(Failure::Colon);
                    }
                    self.at += 1;
                    self.value()?;
                    self.space();
                    match self.peek()? {
                        ',' => self.at += 1,
                        '}' => {
                            self.at += 1;
                            return Ok(());
                        }
                        _ => return Err(Failure::CommaBrace),
                    }
                }
            }
            '[' => {
                self.at += 1;
                self.space();
                if self.peek()? == ']' {
                    self.at += 1;
                    return Ok(());
                }
                loop {
                    self.value()?;
                    self.space();
                    match self.peek()? {
                        ',' => self.at += 1,
                        ']' => {
                            self.at += 1;
                            return Ok(());
                        }
                        _ => return Err(Failure::CommaBracket),
                    }
                }
            }
            '"' => self.string(),
            't' => self.word("true"),
            'f' => self.word("false"),
            'n' => self.word("null"),
            '-' | '0'..='9' => self.number(),
            _ => Err(Failure::Token),
        }
    }
}
