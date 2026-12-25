//! A bot's own skills (`server/skills.ts` of pinned Node): the protected manifest at `skill-state/<bot>/skills.json`,
//! the folders under `workspaces/<bot>/skills`, and the links Claude Code, Codex and Grok load them through.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::files::{
    EntryState, directory_state, entry_exists, lexical, make_private_dir, read_json,
    read_no_follow, sha256_hex, write_json,
};
use super::md::{SKILL_FILE_MAX_BYTES, disables_model_invocation, is_skill_name, parse_skill_md};

pub(crate) const LEARN_SOURCE_PREFIX: &str = "learn:";
const NATIVE_SKILL_DIRS: [&str; 3] = [".claude/skills", ".agents/skills", ".grok/skills"];
const MAX_SKILL_REFERENCES: usize = 8;
const REFERENCE_MAX_BYTES: u64 = 32 * 1024;
const FOLDER_FILES_MAX: usize = 200;
const FOLDER_DEPTH: usize = 8;
pub const CHANGED_WARNING: &str = "stored skill files changed after review — enablement is blocked";

fn sha_like(value: &Value) -> bool {
    static SHA: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[a-f0-9]{64}\z").expect("sha256"));
    value.as_str().is_some_and(|text| SHA.is_match(text))
}

fn strings(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().all(Value::is_string))
}

/// `skillManifestEntrySchema`: the entry in the schema's key order, unknown keys dropped; None when it does not parse.
pub(crate) fn normalize_entry(entry: &Value) -> Option<Map<String, Value>> {
    static INSTALL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[a-f0-9]{32}\z").expect("install id"));
    static COMMIT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[0-9a-f]{40}\z").expect("commit"));
    let entry = entry.as_object()?;
    let mut out = Map::new();
    let required = |key: &str, ok: bool| ok.then(|| entry.get(key).cloned()).flatten();
    out.insert(
        "description".into(),
        required("description", entry.get("description")?.is_string())?,
    );
    out.insert(
        "enabled".into(),
        required("enabled", entry.get("enabled")?.is_boolean())?,
    );
    out.insert(
        "source".into(),
        required("source", entry.get("source")?.is_string())?,
    );
    out.insert(
        "sha256".into(),
        required("sha256", sha_like(entry.get("sha256")?))?,
    );
    out.insert(
        "importedAt".into(),
        required("importedAt", entry.get("importedAt")?.is_string())?,
    );
    for key in ["license", "compatibility"] {
        if let Some(value) = entry.get(key) {
            if !value.is_string() {
                return None;
            }
            out.insert(key.into(), value.clone());
        }
    }
    out.insert(
        "warnings".into(),
        required("warnings", strings(entry.get("warnings")?))?,
    );
    out.insert(
        "skippedFiles".into(),
        required("skippedFiles", strings(entry.get("skippedFiles")?))?,
    );
    if let Some(value) = entry.get("referencesSha256") {
        if !sha_like(value) {
            return None;
        }
        out.insert("referencesSha256".into(), value.clone());
    }
    if let Some(value) = entry.get("files") {
        if !strings(value)
            || value
                .as_array()
                .is_some_and(|files| files.len() > FOLDER_FILES_MAX)
        {
            return None;
        }
        out.insert("files".into(), value.clone());
    }
    if let Some(value) = entry.get("filesSha256") {
        if !sha_like(value) {
            return None;
        }
        out.insert("filesSha256".into(), value.clone());
    }
    if let Some(github) = entry.get("github") {
        let github = github.as_object()?;
        let mut origin = Map::new();
        for key in ["owner", "repo", "ref"] {
            let value = github.get(key)?.as_str().filter(|text| !text.is_empty())?;
            origin.insert(key.into(), json!(value));
        }
        let commit = github
            .get("commit")?
            .as_str()
            .filter(|text| COMMIT.is_match(text))?;
        origin.insert("commit".into(), json!(commit));
        origin.insert("path".into(), json!(github.get("path")?.as_str()?));
        out.insert("github".into(), Value::Object(origin));
    }
    if let Some(value) = entry.get("appliedStageId") {
        out.insert("appliedStageId".into(), json!(value.as_str()?));
    }
    if let Some(value) = entry.get("storageRevision") {
        if !sha_like(value) {
            return None;
        }
        out.insert("storageRevision".into(), value.clone());
    }
    if let Some(stamp) = entry.get("package") {
        let stamp = stamp.as_object()?;
        let mut kept = Map::new();
        kept.insert(
            "installId".into(),
            json!(
                stamp
                    .get("installId")?
                    .as_str()
                    .filter(|id| INSTALL.is_match(id))?
            ),
        );
        let key = stamp
            .get("key")?
            .as_str()
            .filter(|key| (1..=64).contains(&crate::data::js_len(key)))?;
        kept.insert("key".into(), json!(key));
        let release = stamp
            .get("release")?
            .as_str()
            .filter(|text| (1..=40).contains(&crate::data::js_len(text)))?;
        kept.insert("release".into(), json!(release));
        for key in ["r", "w"] {
            if !sha_like(stamp.get(key)?) {
                return None;
            }
            kept.insert(key.into(), stamp[key].clone());
        }
        if let Some(via) = stamp.get("via") {
            if via != "preset" {
                return None;
            }
            kept.insert("via".into(), via.clone());
        }
        out.insert("package".into(), Value::Object(kept));
    }
    if let Some(mark) = entry.get("allBots") {
        let mark = mark.as_object()?;
        let mut kept = Map::new();
        kept.insert(
            "store".into(),
            json!(
                mark.get("store")?
                    .as_str()
                    .filter(|text| crate::data::js_len(text) <= 64)?
            ),
        );
        kept.insert(
            "sha256".into(),
            json!(
                mark.get("sha256")?
                    .as_str()
                    .filter(|text| crate::data::js_len(text) <= 200)?
            ),
        );
        if let Some(adopted) = mark.get("adopted") {
            if adopted != &Value::Bool(true) {
                return None;
            }
            kept.insert("adopted".into(), json!(true));
        }
        out.insert("allBots".into(), Value::Object(kept));
    }
    Some(out)
}

/// `manifestFromFile`: None when the file is unreadable or any entry fails the schema.
fn manifest_from_file(path: &Path) -> Option<Map<String, Value>> {
    let parsed = read_json(path)?;
    let mut manifest = Map::new();
    for (name, entry) in parsed.as_object()? {
        let entry = normalize_entry(entry)?;
        if is_skill_name(name) {
            manifest.insert(name.clone(), Value::Object(entry));
        }
    }
    Some(manifest)
}

pub(crate) fn file_path_problem(path: &str) -> bool {
    static DEVICE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\A(?:con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³])(?:\..*)?\z")
            .expect("device name")
    });
    let parts: Vec<&str> = path.split('/').collect();
    for part in &parts {
        let unsafe_char = part
            .chars()
            .any(|c| c < ' ' || c == '\u{7f}' || "<>:\"|?*\\".contains(c));
        if part.is_empty()
            || *part == "."
            || *part == ".."
            || unsafe_char
            || part.ends_with(['.', ' '])
            || DEVICE.is_match(part)
            || part.len() > 255
            || part.starts_with('.')
            || ["__pycache__", "node_modules", "venv"].contains(&part.to_lowercase().as_str())
        {
            return true;
        }
    }
    parts.len() > FOLDER_DEPTH
}

/// `skillFolderDigest`: one hash over the named files beside SKILL.md, each with its executable bit.
pub(crate) fn folder_digest(dir: &Path, paths: &[String]) -> Option<String> {
    if directory_state(dir) != EntryState::Directory {
        return None;
    }
    let mut sorted: Vec<&String> = paths.iter().collect();
    sorted.sort_by_cached_key(|path| path.encode_utf16().collect::<Vec<_>>());
    let mut hash = String::new();
    for path in sorted {
        if file_path_problem(path) {
            return None;
        }
        let parts: Vec<&str> = path.split('/').collect();
        for depth in 1..parts.len() {
            if directory_state(
                &parts[..depth]
                    .iter()
                    .fold(dir.to_path_buf(), |at, part| at.join(part)),
            ) != EntryState::Directory
            {
                return None;
            }
        }
        let full = parts
            .iter()
            .fold(dir.to_path_buf(), |at, part| at.join(part));
        let meta = fs::symlink_metadata(&full).ok()?;
        if !meta.is_file() {
            return None;
        }
        #[cfg(unix)]
        let executable = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o100 != 0;
        #[cfg(not(unix))]
        let executable = false;
        let bytes = read_no_follow(&full, None)?;
        hash.push_str(&format!(
            "{path}\0{}\0{}\n",
            if executable { "x" } else { "-" },
            sha256_hex(&bytes)
        ));
    }
    Some(sha256_hex(hash.as_bytes()))
}

pub(crate) fn is_reference_path(path: &str) -> bool {
    static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\Areferences/[a-z0-9][a-z0-9-]{0,63}\.md\z").expect("reference path")
    });
    REFERENCE.is_match(path)
}

/// `readReferenceFiles`.
pub(crate) fn reference_files(directory: &Path) -> Option<Vec<(String, Vec<u8>)>> {
    let references = directory.join("references");
    if directory_state(&references) != EntryState::Directory {
        return None;
    }
    let mut names: Vec<String> = fs::read_dir(&references)
        .ok()?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort_by_cached_key(|name| name.encode_utf16().collect::<Vec<_>>());
    if names.is_empty() || names.len() > MAX_SKILL_REFERENCES {
        return None;
    }
    let mut files = Vec::new();
    for name in names {
        let path = format!("references/{name}");
        if !is_reference_path(&path) {
            return None;
        }
        let meta = fs::symlink_metadata(references.join(&name)).ok()?;
        if !meta.is_file() || meta.len() > REFERENCE_MAX_BYTES {
            return None;
        }
        let text = fs::read_to_string(references.join(&name)).ok()?;
        files.push((path, text.into_bytes()));
    }
    Some(files)
}

/// `skillReferencesSha256`.
pub(crate) fn references_sha256(files: &[(String, Vec<u8>)]) -> Option<String> {
    let mut references: Vec<&(String, Vec<u8>)> = files
        .iter()
        .filter(|(path, _)| path != "SKILL.md")
        .collect();
    if references.is_empty() {
        return None;
    }
    references.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    let mut hash = String::new();
    for (path, content) in references {
        hash.push_str(&format!("{path}\0{}\n", sha256_hex(content)));
    }
    Some(sha256_hex(hash.as_bytes()))
}

/// `learnedSkillDirectoryMatches`.
pub(crate) fn learned_directory_matches(
    directory: &Path,
    sha256: &str,
    references: Option<&str>,
) -> bool {
    if directory_state(directory) != EntryState::Directory {
        return false;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return false;
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort_by_cached_key(|name| name.encode_utf16().collect::<Vec<_>>());
    let expected: &[&str] = if references.is_some() {
        &["SKILL.md", "references"]
    } else {
        &["SKILL.md"]
    };
    if names != expected {
        return false;
    }
    let file = directory.join("SKILL.md");
    if !fs::symlink_metadata(&file).is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    if fs::read(&file)
        .map(|bytes| sha256_hex(&bytes))
        .ok()
        .as_deref()
        != Some(sha256)
    {
        return false;
    }
    match references {
        None => true,
        Some(expected) => {
            reference_files(directory)
                .and_then(|files| references_sha256(&files))
                .as_deref()
                == Some(expected)
        }
    }
}

fn text<'a>(entry: &'a Map<String, Value>, key: &str) -> &'a str {
    entry.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// The bots' own skills under one data folder.
pub struct OwnSkills {
    data_dir: PathBuf,
}

impl OwnSkills {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn workspace_dir(&self, bot_id: &str) -> PathBuf {
        self.data_dir.join("workspaces").join(bot_id)
    }

    pub(crate) fn skills_dir(&self, bot_id: &str) -> PathBuf {
        self.workspace_dir(bot_id).join("skills")
    }

    pub fn state_dir(&self, bot_id: &str) -> PathBuf {
        self.data_dir.join("skill-state").join(bot_id)
    }

    fn manifest_path(&self, bot_id: &str) -> PathBuf {
        self.state_dir(bot_id).join("skills.json")
    }

    /// `ensureSkillsRoot`.
    pub(crate) fn ensure_skills_root(&self, bot_id: &str) -> Option<PathBuf> {
        let root = self.skills_dir(bot_id);
        match directory_state(&root) {
            EntryState::Unsafe => return None,
            EntryState::Missing => make_private_dir(&root).ok()?,
            EntryState::Directory => {}
        }
        (directory_state(&root) == EntryState::Directory).then_some(root)
    }

    /// `manifestIfReadable`: None when the protected manifest exists but can't be read, where `manifest` answers empty.
    pub(crate) fn manifest_if_readable(&self, bot_id: &str) -> Option<Map<String, Value>> {
        let path = self.manifest_path(bot_id);
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Some(self.manifest(bot_id))
            }
            Err(_) => None,
            Ok(_) => manifest_from_file(&path),
        }
    }

    pub(crate) fn existing_root(&self, bot_id: &str) -> Option<PathBuf> {
        let root = self.skills_dir(bot_id);
        (directory_state(&root) == EntryState::Directory).then_some(root)
    }

    /// `readManifest`: corrupt protected state fails closed; a legacy manifest in the workspace comes over switched off.
    pub fn manifest(&self, bot_id: &str) -> Map<String, Value> {
        let secure = self.manifest_path(bot_id);
        if secure.exists() {
            return manifest_from_file(&secure).unwrap_or_default();
        }
        let Some(root) = self.existing_root(bot_id) else {
            return Map::new();
        };
        let legacy = root.join("skills.json");
        if !legacy.exists() {
            return Map::new();
        }
        let mut migrated = Map::new();
        for (name, entry) in manifest_from_file(&legacy).unwrap_or_default() {
            let mut entry = entry.as_object().cloned().unwrap_or_default();
            entry.shift_remove("appliedStageId");
            entry.shift_remove("storageRevision");
            entry.insert("enabled".into(), json!(false));
            migrated.insert(name, Value::Object(entry));
        }
        let _ = self.write_manifest(bot_id, &migrated);
        let _ = fs::remove_file(&legacy);
        migrated
    }

    pub(crate) fn write_manifest(
        &self,
        bot_id: &str,
        manifest: &Map<String, Value>,
    ) -> std::io::Result<()> {
        write_json(
            &self.manifest_path(bot_id),
            &Value::Object(manifest.clone()),
        )
    }

    /// `skillDirectory`.
    pub(crate) fn directory(
        &self,
        bot_id: &str,
        name: &str,
        entry: &Map<String, Value>,
    ) -> Option<PathBuf> {
        let root = self.existing_root(bot_id)?;
        let directory = match entry.get("storageRevision").and_then(Value::as_str) {
            None => root.join(name),
            Some(revision) => {
                let revisions = root.join(".revisions");
                if directory_state(&revisions) != EntryState::Directory {
                    return None;
                }
                revisions.join(revision)
            }
        };
        (directory_state(&directory) == EntryState::Directory).then_some(directory)
    }

    fn target(&self, bot_id: &str, name: &str, entry: &Map<String, Value>) -> PathBuf {
        let root = self.workspace_dir(bot_id).join("skills");
        match entry.get("storageRevision").and_then(Value::as_str) {
            Some(revision) => root.join(".revisions").join(revision),
            None => root.join(name),
        }
    }

    /// `skillContentMatches`.
    pub(crate) fn intact(&self, bot_id: &str, name: &str, entry: &Map<String, Value>) -> bool {
        let Some(directory) = self.directory(bot_id, name, entry) else {
            return false;
        };
        let file = directory.join("SKILL.md");
        if !fs::symlink_metadata(&file).is_ok_and(|meta| meta.is_file()) {
            return false;
        }
        if fs::read(&file)
            .map(|bytes| sha256_hex(&bytes))
            .ok()
            .as_deref()
            != Some(text(entry, "sha256"))
        {
            return false;
        }
        if let Some(expected) = entry.get("filesSha256").and_then(Value::as_str) {
            let files: Vec<String> = entry
                .get("files")
                .and_then(Value::as_array)
                .map(|files| {
                    files
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            if folder_digest(&directory, &files).as_deref() != Some(expected) {
                return false;
            }
        }
        match entry.get("referencesSha256").and_then(Value::as_str) {
            None => true,
            Some(expected) => {
                reference_files(&directory)
                    .and_then(|files| references_sha256(&files))
                    .as_deref()
                    == Some(expected)
            }
        }
    }

    /// `skillListing`.
    pub(crate) fn listing(&self, bot_id: &str, name: &str, entry: &Map<String, Value>) -> Value {
        let intact = self.intact(bot_id, name, entry);
        let mut out = Map::new();
        out.insert("name".into(), json!(name));
        for (key, value) in entry {
            if !["appliedStageId", "storageRevision", "package", "allBots"].contains(&key.as_str())
            {
                out.insert(key.clone(), value.clone());
            }
        }
        out.insert(
            "enabled".into(),
            json!(entry.get("enabled") == Some(&Value::Bool(true)) && intact),
        );
        out.insert(
            "editable".into(),
            json!(
                text(entry, "source").starts_with(LEARN_SOURCE_PREFIX)
                    && !text(entry, "appliedStageId").is_empty()
            ),
        );
        if !intact {
            let mut warnings = entry
                .get("warnings")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            warnings.push(json!(CHANGED_WARNING));
            out.insert("warnings".into(), Value::Array(warnings));
        }
        let skill_md = if intact {
            self.read_file(bot_id, name)
        } else {
            None
        };
        if disables_model_invocation(skill_md.as_deref()) {
            out.insert("disableModelInvocation".into(), json!(true));
        }
        Value::Object(out)
    }

    /// `listSkills`.
    pub fn list(&self, bot_id: &str) -> Vec<Value> {
        let manifest = self.manifest(bot_id);
        let mut names: Vec<&String> = manifest.keys().collect();
        names.sort();
        names
            .into_iter()
            .map(|name| {
                self.listing(
                    bot_id,
                    name,
                    manifest[name].as_object().expect("normalized entry"),
                )
            })
            .collect()
    }

    /// `readSkillFile`: only the reviewed text.
    pub fn read_file(&self, bot_id: &str, name: &str) -> Option<String> {
        if !is_skill_name(name) {
            return None;
        }
        let manifest = self.manifest(bot_id);
        let entry = manifest.get(name)?.as_object()?;
        let directory = self.directory(bot_id, name, entry)?;
        let bytes = read_no_follow(&directory.join("SKILL.md"), Some(SKILL_FILE_MAX_BYTES))?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        (sha256_hex(text.as_bytes()) == self::text(entry, "sha256")).then_some(text)
    }

    /// `setSkillEnabled`.
    pub fn set_enabled(&self, bot_id: &str, name: &str, enabled: bool) -> Result<Value, String> {
        if !is_skill_name(name) {
            return Err("invalid skill name".into());
        }
        let mut manifest = self.manifest(bot_id);
        let Some(entry) = manifest.get(name).and_then(Value::as_object).cloned() else {
            return Err(format!("no imported skill named \"{name}\""));
        };
        if enabled && !self.intact(bot_id, name, &entry) {
            return Err(
                "stored skill files changed after review — remove and import or learn it again"
                    .into(),
            );
        }
        let mut entry = entry;
        entry.insert("enabled".into(), json!(enabled));
        manifest.insert(name.to_owned(), Value::Object(entry.clone()));
        self.write_manifest(bot_id, &manifest)
            .map_err(|error| error.to_string())?;
        self.sync_links(bot_id);
        Ok(self.listing(bot_id, name, &entry))
    }

    pub(crate) fn remove_revision(
        &self,
        bot_id: &str,
        revision: &str,
        sha256: &str,
        references: Option<&str>,
    ) {
        let Some(root) = self.existing_root(bot_id) else {
            return;
        };
        let revisions = root.join(".revisions");
        if directory_state(&revisions) != EntryState::Directory {
            return;
        }
        let directory = revisions.join(revision);
        if learned_directory_matches(&directory, sha256, references) {
            let _ = fs::remove_dir_all(directory);
        }
    }

    fn remove_revisions_named(&self, bot_id: &str, name: &str) {
        static REVISION: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\A[a-f0-9]{64}\z").expect("revision"));
        let Some(root) = self.existing_root(bot_id) else {
            return;
        };
        let revisions = root.join(".revisions");
        if directory_state(&revisions) != EntryState::Directory {
            return;
        }
        let Ok(entries) = fs::read_dir(&revisions) else {
            return;
        };
        for entry in entries.flatten() {
            let revision = entry.file_name().to_string_lossy().into_owned();
            if !REVISION.is_match(&revision) {
                continue;
            }
            let directory = revisions.join(&revision);
            if directory_state(&directory) != EntryState::Directory {
                continue;
            }
            let file = directory.join("SKILL.md");
            let fits = fs::symlink_metadata(&file)
                .is_ok_and(|meta| meta.is_file() && meta.len() <= SKILL_FILE_MAX_BYTES);
            if !fits {
                continue;
            }
            let named = fs::read_to_string(&file)
                .ok()
                .and_then(|text| parse_skill_md(&text).ok());
            if named.is_some_and(|skill| skill.name == name) {
                let _ = fs::remove_dir_all(&directory);
            }
        }
    }

    /// `removeSkill`.
    pub fn remove(&self, bot_id: &str, name: &str) -> Result<(), String> {
        if !is_skill_name(name) {
            return Err("invalid skill name".into());
        }
        let mut manifest = self.manifest(bot_id);
        let Some(entry) = manifest.get(name).and_then(Value::as_object).cloned() else {
            return Err(format!("no imported skill named \"{name}\""));
        };
        let root = self.skills_dir(bot_id);
        if directory_state(&root) == EntryState::Unsafe {
            return Err(
                "the workspace skills path is a symlink or file; refusing to remove through it"
                    .into(),
            );
        }
        let revision = entry.get("storageRevision").and_then(Value::as_str);
        let target = revision.is_none().then(|| root.join(name));
        let was_directory = target
            .as_deref()
            .is_some_and(|target| directory_state(target) == EntryState::Directory);
        manifest.shift_remove(name);
        self.write_manifest(bot_id, &manifest)
            .map_err(|error| error.to_string())?;
        self.sync_links(bot_id);
        match (revision, target) {
            (Some(revision), _) => self.remove_revision(
                bot_id,
                revision,
                text(&entry, "sha256"),
                entry.get("referencesSha256").and_then(Value::as_str),
            ),
            (None, Some(target)) if was_directory => {
                let _ = fs::remove_dir_all(target);
            }
            _ => {}
        }
        self.remove_revisions_named(bot_id, name);
        Ok(())
    }

    fn managed_links_path(&self, bot_id: &str) -> PathBuf {
        self.state_dir(bot_id).join("managed-links.json")
    }

    fn managed_links(&self, bot_id: &str) -> Vec<String> {
        read_json(&self.managed_links_path(bot_id))
            .and_then(|value| {
                let items = value.as_array()?;
                items.iter().all(Value::is_string).then(|| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|name| is_skill_name(name))
                        .map(str::to_owned)
                        .collect()
                })
            })
            .unwrap_or_default()
    }

    fn write_managed_links(&self, bot_id: &str, names: &[String]) {
        let mut names: Vec<String> = names.to_vec();
        names.sort();
        names.dedup();
        let path = self.managed_links_path(bot_id);
        let value = json!(names);
        let text = format!(
            "{}\n",
            serde_json::to_string_pretty(&value).unwrap_or_default()
        );
        if fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            let _ = write_json(&path, &value);
        }
    }

    /// `syncSkillLinks` for the bot's own folder: a link per enabled, intact skill in each native skill folder, and the
    /// app's old links taken away. A link a person or the bot put there is never removed.
    pub fn sync_links(&self, bot_id: &str) {
        let root = self.workspace_dir(bot_id);
        let previously = self.managed_links(bot_id);
        if directory_state(&self.skills_dir(bot_id)) == EntryState::Unsafe {
            self.unlink_for_unsafe_root(bot_id, &root, &previously);
            return;
        }
        let manifest = self.manifest(bot_id);
        let mut enabled: Vec<(String, PathBuf)> = manifest
            .iter()
            .filter_map(|(name, entry)| {
                let entry = entry.as_object()?;
                (entry.get("enabled") == Some(&Value::Bool(true))
                    && self.intact(bot_id, name, entry))
                .then(|| (name.clone(), self.target(bot_id, name, entry)))
            })
            .collect();
        enabled.sort_by(|a, b| a.0.cmp(&b.0));
        let mut managed = Vec::new();
        for dir in NATIVE_SKILL_DIRS {
            let Some(link_dir) = native_link_directory(&root, dir, !enabled.is_empty()) else {
                continue;
            };
            let mut existing: Vec<String> = fs::read_dir(&link_dir)
                .map(|entries| {
                    entries
                        .flatten()
                        .map(|entry| entry.file_name().to_string_lossy().into_owned())
                        .filter(|name| is_skill_name(name))
                        .collect()
                })
                .unwrap_or_default();
            for name in &previously {
                if !existing.contains(name) {
                    existing.push(name.clone());
                }
            }
            for name in existing {
                let link = link_dir.join(&name);
                let target = enabled
                    .iter()
                    .find(|(skill, _)| *skill == name)
                    .map(|(_, target)| target);
                let was_managed = previously.contains(&name);
                let keep = target.is_some_and(|target| link_points_to(&link, target))
                    || (link_targets_owned_skill(
                        &link,
                        &root,
                        &name,
                        was_managed,
                        link.parent().unwrap_or(&link_dir),
                    ) && self.remove_owned_link(bot_id, &link, &root, &name, was_managed));
                if keep {
                    managed.push(name);
                }
            }
            for (name, target) in &enabled {
                let link = link_dir.join(name);
                if link_points_to(&link, target) {
                    managed.push(name.clone());
                    continue;
                }
                #[cfg(unix)]
                if std::os::unix::fs::symlink(target, &link).is_ok() {
                    managed.push(name.clone());
                }
            }
        }
        self.write_managed_links(bot_id, &managed);
    }

    fn unlink_for_unsafe_root(&self, bot_id: &str, root: &Path, previously: &[String]) {
        let mut managed = Vec::new();
        for dir in NATIVE_SKILL_DIRS {
            let Some(link_dir) = native_link_directory(root, dir, false) else {
                continue;
            };
            let mut names: Vec<String> = fs::read_dir(&link_dir)
                .map(|entries| {
                    entries
                        .flatten()
                        .map(|entry| entry.file_name().to_string_lossy().into_owned())
                        .filter(|name| is_skill_name(name))
                        .collect()
                })
                .unwrap_or_default();
            for name in previously {
                if !names.contains(name) {
                    names.push(name.clone());
                }
            }
            for name in names {
                let link = link_dir.join(&name);
                let was_managed = previously.contains(&name);
                if link_targets_owned_skill(&link, root, &name, was_managed, &link_dir)
                    && self.remove_owned_link(bot_id, &link, root, &name, was_managed)
                {
                    managed.push(name);
                }
            }
        }
        self.write_managed_links(bot_id, &managed);
    }

    /// `removeOwnedNativeLink`: moved aside first, so a name replaced meanwhile is put back. True: try again later.
    fn remove_owned_link(
        &self,
        bot_id: &str,
        link: &Path,
        root: &Path,
        name: &str,
        was_managed: bool,
    ) -> bool {
        let aside = self.state_dir(bot_id).join("link-removal");
        if make_private_dir(&aside).is_err() {
            return true;
        }
        let moved = aside.join(uuid::Uuid::new_v4().to_string());
        if fs::rename(link, &moved).is_err() {
            return link_targets_owned_skill(
                link,
                root,
                name,
                was_managed,
                link.parent().unwrap_or(link),
            );
        }
        if link_targets_owned_skill(
            &moved,
            root,
            name,
            was_managed,
            link.parent().unwrap_or(link),
        ) {
            if fs::remove_file(&moved).is_ok() {
                return false;
            }
            if !entry_exists(link) {
                let _ = fs::rename(&moved, link);
            }
            return true;
        }
        if !entry_exists(link) {
            let _ = fs::rename(&moved, link);
        }
        false
    }

    /// `readSkillReferences`: empty without references, None when they no longer match review.
    pub fn references(&self, bot_id: &str, name: &str) -> Option<Vec<(String, String)>> {
        if !is_skill_name(name) {
            return None;
        }
        let manifest = self.manifest(bot_id);
        let entry = manifest.get(name)?.as_object()?;
        let Some(expected) = entry.get("referencesSha256").and_then(Value::as_str) else {
            return Some(Vec::new());
        };
        let directory = self.directory(bot_id, name, entry)?;
        if !learned_directory_matches(&directory, text(entry, "sha256"), Some(expected)) {
            return None;
        }
        reference_files(&directory).map(|files| {
            files
                .into_iter()
                .map(|(path, bytes)| (path, String::from_utf8_lossy(&bytes).into_owned()))
                .collect()
        })
    }

    /// Where the links to this bot's enabled skills point.
    pub fn link_targets(&self, bot_id: &str) -> Vec<(String, PathBuf)> {
        self.manifest(bot_id)
            .iter()
            .filter_map(|(name, entry)| {
                let entry = entry.as_object()?;
                (entry.get("enabled") == Some(&Value::Bool(true)))
                    .then(|| (name.clone(), self.target(bot_id, name, entry)))
            })
            .collect()
    }
}

/// `nativeLinkDirectory`: two app-made levels, each a real folder, never followed through a link.
fn native_link_directory(root: &Path, relative: &str, create: bool) -> Option<PathBuf> {
    let (family, leaf) = relative.split_once('/')?;
    let family_dir = root.join(family);
    if create && directory_state(&family_dir) == EntryState::Missing {
        make_one_dir(&family_dir).ok()?;
    }
    if directory_state(&family_dir) != EntryState::Directory {
        return None;
    }
    let link_dir = family_dir.join(leaf);
    if create && directory_state(&link_dir) == EntryState::Missing {
        make_one_dir(&link_dir).ok()?;
    }
    (directory_state(&link_dir) == EntryState::Directory).then_some(link_dir)
}

pub(crate) fn make_one_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(path)
    }
}

/// `nativeLinkPointsToSkill`.
fn link_points_to(link: &Path, target: &Path) -> bool {
    if !fs::symlink_metadata(link).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return false;
    }
    match (fs::canonicalize(link), fs::canonicalize(target)) {
        (Ok(real), Ok(wanted)) => real == wanted,
        _ => fs::read_link(link)
            .map(|raw| lexical(&link.parent().unwrap_or(link).join(raw)) == lexical(target))
            .unwrap_or(false),
    }
}

/// `nativeLinkDirectlyTargetsOwnedSkill`: the link text names the skill's own folder, or a revision the app managed.
fn link_targets_owned_skill(
    link: &Path,
    root: &Path,
    name: &str,
    revision_managed: bool,
    base: &Path,
) -> bool {
    static REVISION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A\.revisions/[a-f0-9]{64}\z").expect("revision path"));
    if !fs::symlink_metadata(link).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return false;
    }
    let Ok(raw) = fs::read_link(link) else {
        return false;
    };
    let resolved = lexical(&base.join(raw));
    let skills = lexical(&root.join("skills"));
    let Ok(inside) = resolved.strip_prefix(&skills) else {
        return false;
    };
    let inside = inside.to_string_lossy().replace('\\', "/");
    inside == name || (revision_managed && REVISION.is_match(&inside))
}
