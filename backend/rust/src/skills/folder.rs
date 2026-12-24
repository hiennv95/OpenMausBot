//! A skill folder brought in from outside (`skill-folder.ts` and `electron/skill-folder-plan.mjs` of pinned Node): what
//! of a listing comes in, SKILL.md first and shallow files before deep ones within the limits, written once into a fresh
//! folder and checked by hash whenever it is used, never read or written through a link.

use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;

use super::files::{EntryState, directory_state, entry_exists, sha256_hex};
use super::md::{SKILL_FILE_MAX_BYTES, parse_skill_md, scan_skill_text};
use super::own::{OwnSkills, folder_digest, make_one_dir};

pub const FOLDER_FILES: usize = 200;
pub const FOLDER_BYTES: usize = 16 * 1024 * 1024;
pub const FOLDER_FILE_BYTES: usize = 2 * 1024 * 1024;
pub const FOLDER_DEPTH: usize = 8;
const SKIP_REPORT_MAX: usize = 20;
const MAX_WARNINGS: usize = 20;

/// One file of a folder listing.
#[derive(Clone)]
pub struct FolderFile {
    pub path: String,
    pub content: Vec<u8>,
    pub executable: bool,
}

pub(crate) fn unsafe_name(part: &str) -> bool {
    static DEVICE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\A(?:con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³])(?:\..*)?\z")
            .expect("device name")
    });
    part.is_empty()
        || part == "."
        || part == ".."
        || part
            .chars()
            .any(|c| c < ' ' || c == '\u{7f}' || "<>:\"|?*\\".contains(c))
        || part.ends_with(['.', ' '])
        || DEVICE.is_match(part)
        || part.len() > 255
}

/// `skillFilePathProblem`: why `path` may not be written inside a skill folder.
pub fn path_problem(path: &str, folder: bool) -> Option<&'static str> {
    let parts: Vec<&str> = path.split('/').collect();
    for part in &parts {
        if unsafe_name(part) {
            return Some("name");
        }
        if part.starts_with('.') {
            return Some("hidden");
        }
        if ["__pycache__", "node_modules", "venv"].contains(&part.to_lowercase().as_str()) {
            return Some("generated");
        }
    }
    (parts.len() > FOLDER_DEPTH - usize::from(folder)).then_some("deep")
}

fn utf16(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn comparable(path: &str) -> String {
    path.nfc().collect::<String>().to_lowercase()
}

/// `planSkillFolder`: the files that come in, in the order they are written, and the ones skipped with why.
pub fn plan(entries: &[FolderFile]) -> (Vec<FolderFile>, Vec<Value>) {
    let depth = |path: &str| path.split('/').count();
    let mut ordered: Vec<&FolderFile> = entries.iter().collect();
    ordered.sort_by(|a, b| {
        depth(&a.path)
            .cmp(&depth(&b.path))
            .then_with(|| utf16(&a.path).cmp(&utf16(&b.path)))
    });
    let skill_md = ordered.iter().position(|entry| entry.path == "SKILL.md");
    let mut take: Vec<FolderFile> = skill_md
        .map(|at| vec![ordered[at].clone()])
        .unwrap_or_default();
    let mut skipped = Vec::new();
    let mut held: Vec<(String, String, bool)> = Vec::new();
    if skill_md.is_some() {
        held.push(("skill.md".into(), "SKILL.md".into(), false));
    }
    let mut bytes = take.first().map_or(0, |file| file.content.len());
    for (index, entry) in ordered.iter().enumerate() {
        if Some(index) == skill_md {
            continue;
        }
        let mut skip = |reason: &str| skipped.push(json!({ "path": entry.path, "reason": reason }));
        if let Some(problem) = path_problem(&entry.path, false) {
            skip(problem);
            continue;
        }
        let parts: Vec<&str> = entry.path.split('/').collect();
        let clashes = (0..parts.len()).any(|at| {
            let prefix = parts[..=at].join("/");
            held.iter()
                .find(|held| held.0 == comparable(&prefix))
                .is_some_and(|holder| at == parts.len() - 1 || !holder.2 || holder.1 != prefix)
        });
        if entry.content.len() > FOLDER_FILE_BYTES {
            skip("large");
        } else if clashes {
            skip("duplicate");
        } else if take.len() >= FOLDER_FILES || bytes + entry.content.len() > FOLDER_BYTES {
            skip("full");
        } else {
            take.push((*entry).clone());
            bytes += entry.content.len();
            for at in 0..parts.len() {
                let prefix = parts[..=at].join("/");
                let key = comparable(&prefix);
                held.retain(|held| held.0 != key);
                held.push((key, prefix, at < parts.len() - 1));
            }
        }
    }
    (take, skipped)
}

fn is_script(file: &FolderFile) -> bool {
    static SCRIPT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\.(?:sh|bash|zsh|fish|ps1|psm1|bat|cmd|py|rb|pl|php|lua|js|mjs|cjs|ts)\z")
            .expect("script")
    });
    file.executable || SCRIPT.is_match(&file.path)
}

/// `skillImportSummary`.
pub fn import_summary(name: &str, files: &[FolderFile], skipped: &[Value]) -> Value {
    json!({
        "name": name,
        "files": files.len(),
        "scripts": files.iter().filter(|file| is_script(file)).count(),
        "skipped": skipped.iter().take(SKIP_REPORT_MAX).collect::<Vec<_>>(),
        "skippedCount": skipped.len(),
    })
}

/// `skillFileText`: the text of a file, or None for one that is not UTF-8 text.
fn file_text(content: &[u8]) -> Option<&str> {
    std::str::from_utf8(content)
        .ok()
        .filter(|text| !text.contains('\0'))
}

/// `scanSkillFolder`.
pub fn scan_folder(skill_md: &str, files: &[(String, String)]) -> Vec<String> {
    let mut all: Vec<String> = scan_skill_text(skill_md)
        .into_iter()
        .map(str::to_owned)
        .collect();
    for (path, text) in files {
        all.extend(
            scan_skill_text(text)
                .into_iter()
                .map(|code| format!("{path}:{code}")),
        );
    }
    let mut unique: Vec<String> = Vec::new();
    for warning in all {
        if !unique.contains(&warning) {
            unique.push(warning);
        }
    }
    if unique.len() > MAX_WARNINGS {
        let more = unique.len() - MAX_WARNINGS;
        unique.truncate(MAX_WARNINGS);
        unique.push(format!("{more} more warnings in its files"));
    }
    unique
}

/// A folder the storage gate admitted.
pub struct Prepared {
    pub skill_md: String,
    pub parsed: super::md::ParsedSkill,
    pub files: Vec<FolderFile>,
    pub warnings: Vec<String>,
    pub skipped: Vec<Value>,
}

/// `prepareSkillFolder`: whoever supplied `files`, only what the plan admits is written.
pub fn prepare(files: &[FolderFile]) -> Result<Prepared, String> {
    let (take, skipped) = plan(files);
    let Some(skill_md) = take.iter().find(|file| file.path == "SKILL.md") else {
        return Err("no SKILL.md found at that location".into());
    };
    if skill_md.content.len() as u64 > SKILL_FILE_MAX_BYTES {
        return Err(format!(
            "SKILL.md is larger than {}KB",
            SKILL_FILE_MAX_BYTES / 1024
        ));
    }
    let Some(text) = file_text(&skill_md.content) else {
        return Err("SKILL.md is not UTF-8 text".into());
    };
    let parsed = parse_skill_md(text)?;
    let beside: Vec<FolderFile> = take
        .iter()
        .filter(|file| file.path != "SKILL.md")
        .cloned()
        .collect();
    let texts: Vec<(String, String)> = beside
        .iter()
        .filter_map(|file| Some((file.path.clone(), file_text(&file.content)?.to_owned())))
        .collect();
    Ok(Prepared {
        warnings: scan_folder(text, &texts),
        skill_md: text.to_owned(),
        parsed,
        files: beside,
        skipped,
    })
}

fn write_file(path: &Path, content: &[u8], executable: bool) -> std::io::Result<()> {
    let mode = if executable { 0o700 } else { 0o600 };
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, mode);
    std::io::Write::write_all(&mut options.open(path)?, content)?;
    #[cfg(unix)]
    fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode))?;
    Ok(())
}

/// `writeSkillFolder`: into `folder`, which must not exist yet, each level created as a real folder.
pub fn write_folder(folder: &Path, skill_md: &[u8], files: &[FolderFile]) -> std::io::Result<()> {
    make_one_dir(folder)?;
    write_file(&folder.join("SKILL.md"), skill_md, false)?;
    for file in files {
        if path_problem(&file.path, false).is_some() {
            return Err(std::io::Error::other(format!(
                "refusing to write {} outside the skill folder",
                serde_json::to_string(&file.path).unwrap_or_default()
            )));
        }
        let parts: Vec<&str> = file.path.split('/').collect();
        let mut at = folder.to_path_buf();
        for part in &parts[..parts.len() - 1] {
            at = at.join(part);
            if directory_state(&at) == EntryState::Missing {
                make_one_dir(&at)?;
            }
            if directory_state(&at) != EntryState::Directory {
                return Err(std::io::Error::other(format!(
                    "{} has no real folder to go in",
                    file.path
                )));
            }
        }
        write_file(&folder.join(&file.path), &file.content, file.executable)?;
    }
    Ok(())
}

fn iso_now() -> String {
    super::learned::iso_now()
}

/// `installSkill(botId, source, files)`: a skill from a folder or a template, switched off until a person reads it.
pub fn install(
    own: &OwnSkills,
    bot_id: &str,
    source: &str,
    files: &[FolderFile],
) -> Result<Value, String> {
    let prepared = prepare(files)?;
    let name = prepared.parsed.name.clone();
    let mut manifest = own.manifest(bot_id);
    if manifest.contains_key(&name) {
        return Err(format!(
            "a skill named \"{name}\" is already imported — choose a different name"
        ));
    }
    let mut entry = Map::new();
    entry.insert("description".into(), json!(prepared.parsed.description));
    entry.insert("enabled".into(), json!(false));
    entry.insert("source".into(), json!(source));
    entry.insert(
        "sha256".into(),
        json!(sha256_hex(prepared.skill_md.as_bytes())),
    );
    entry.insert("importedAt".into(), json!(iso_now()));
    if let Some(license) = &prepared.parsed.license {
        entry.insert("license".into(), json!(license));
    }
    if let Some(compatibility) = &prepared.parsed.compatibility {
        entry.insert("compatibility".into(), json!(compatibility));
    }
    entry.insert("warnings".into(), json!(prepared.warnings));
    entry.insert(
        "skippedFiles".into(),
        Value::Array(
            prepared
                .skipped
                .iter()
                .map(|file| file["path"].clone())
                .collect(),
        ),
    );
    let root = own
        .ensure_skills_root(bot_id)
        .ok_or("the workspace skills path must be a real directory, not a symlink or file")?;
    let target = root.join(&name);
    if entry_exists(&target) {
        if directory_state(&target) != EntryState::Directory {
            return Err(format!(
                "skill path must be a real directory, not a symlink or file: {name}"
            ));
        }
        return Err(format!(
            "skill directory already exists without a matching manifest entry: {name}"
        ));
    }
    let staged = root.join(format!(".install-{name}-{}", uuid::Uuid::new_v4()));
    let mut published = false;
    let outcome = (|| -> Result<(), String> {
        write_folder(&staged, prepared.skill_md.as_bytes(), &prepared.files)
            .map_err(|error| error.to_string())?;
        let paths: Vec<String> = prepared
            .files
            .iter()
            .map(|file| file.path.clone())
            .collect();
        let digest = folder_digest(&staged, &paths);
        if directory_state(&root) != EntryState::Directory || entry_exists(&target) {
            return Err("the workspace skills path changed during installation".into());
        }
        fs::rename(&staged, &target).map_err(|error| error.to_string())?;
        published = true;
        let digest = digest.ok_or("the stored skill could not be read back")?;
        if !prepared.files.is_empty() {
            entry.insert("files".into(), json!(paths));
            entry.insert("filesSha256".into(), json!(digest));
        }
        manifest.insert(name.clone(), Value::Object(entry.clone()));
        own.write_manifest(bot_id, &manifest)
            .map_err(|error| error.to_string())
    })();
    if let Err(error) = outcome {
        let _ = fs::remove_dir_all(if published { &target } else { &staged });
        return Err(format!("skill import was rolled back: {error}"));
    }
    Ok(own.listing(bot_id, &name, &entry))
}
