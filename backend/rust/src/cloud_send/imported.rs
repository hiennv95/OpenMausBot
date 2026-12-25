//! The person's imported skills as a move lists, reads and keeps them. Pinned Node: server/cloud-send-kinds.ts and
//! `storeImportedSkills` of server/imported-skills.ts.
//! What this server cannot be sure to read or order as Node does is refused.

use crate::memory::store::write_atomic;
use crate::skills::imported::ImportedSkills;
use crate::skills::md::is_skill_name;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use super::restore::Unsupported;

const FILES_MAX: usize = 200;
const FILE_MAX: u64 = 512 * 1024;

fn sha256(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

/// `localeCompare` for the characters a path may have here: punctuation, then digits, then letters, lower case first.
fn order(a: &str, b: &str) -> Ordering {
    let primary = |text: &str| -> Vec<(u8, u8)> {
        text.bytes()
            .map(|byte| match byte {
                b'_' => (0, 0),
                b'-' => (0, 1),
                b'.' => (0, 2),
                b'/' => (0, 3),
                b'0'..=b'9' => (1, byte),
                _ => (2, byte.to_ascii_lowercase()),
            })
            .collect()
    };
    let upper =
        |text: &str| -> Vec<bool> { text.bytes().map(|b| b.is_ascii_uppercase()).collect() };
    primary(a)
        .cmp(&primary(b))
        .then_with(|| upper(a).cmp(&upper(b)))
}

struct Files {
    skill_md: Option<String>,
    rest: Vec<(String, String, bool)>,
}

/// `false` where Node takes the folder for no skill at all.
fn walk(folder: &Path, prefix: &str, depth: u8, out: &mut Files) -> Result<bool, Unsupported> {
    if depth > 8 {
        return Ok(false);
    }
    let Ok(entries) = fs::read_dir(folder) else {
        return Ok(false);
    };
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in entries {
        paths.push(entry.map_err(|_| Unsupported)?.path());
    }
    paths.sort();
    for full in paths {
        let name = full
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| {
                name.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            })
            .ok_or(Unsupported)?;
        let path = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        let Ok(info) = fs::symlink_metadata(&full) else {
            return Ok(false);
        };
        if info.is_dir() {
            if !walk(&full, &path, depth + 1, out)? {
                return Ok(false);
            }
            continue;
        }
        if !info.is_file() {
            return Ok(false);
        }
        if info.len() > FILE_MAX || out.rest.len() >= FILES_MAX {
            return Err(Unsupported);
        }
        let Ok(bytes) = fs::read(&full) else {
            return Ok(false);
        };
        let content = String::from_utf8(bytes).map_err(|_| Unsupported)?;
        if path == "SKILL.md" {
            out.skill_md = Some(content);
        } else {
            let executable = info.permissions().mode() & 0o100 != 0;
            out.rest.push((path, content, executable));
        }
    }
    Ok(true)
}

const TEXT_MAX: usize = 512 * 1024;

fn text_within(value: &Value, max: usize) -> Option<&str> {
    value
        .as_str()
        .filter(|text| text.encode_utf16().count() <= max)
}

/// `validRelative`: a path that stays inside the folder it is written under, on any disk a move reaches.
fn valid_relative(path: &str) -> bool {
    let reserved = |part: &str| {
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
            || (stem.len() == 4
                && (stem.starts_with("com") || stem.starts_with("lpt"))
                && matches!(stem.as_bytes()[3], b'1'..=b'9'))
    };
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains(['\\', '\0', ':'])
        && path.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.ends_with(['.', ' '])
                && !reserved(part)
        })
}

/// An imported skill as a move brings it.
pub struct Arriving {
    pub name: String,
    entry: Map<String, Value>,
    skill_md: String,
    files: Vec<(String, String, bool)>,
}

/// `importedSkillSchema`; `None` where Node asks for the files again.
pub fn parse(record: &Value) -> Option<Arriving> {
    let name = record["name"].as_str().filter(|name| is_skill_name(name))?;
    let skill_md = text_within(&record["skillMd"], TEXT_MAX)?;
    let listed = record["files"]
        .as_array()
        .filter(|files| files.len() <= FILES_MAX)?;
    let mut files = Vec::new();
    for file in listed {
        let path = text_within(&file["path"], 400).filter(|path| valid_relative(path))?;
        let content = text_within(&file["content"], TEXT_MAX)?;
        files.push((
            path.to_owned(),
            content.to_owned(),
            file["executable"].as_bool()?,
        ));
    }
    let given = record["entry"].as_object()?;
    let mut entry = Map::new();
    let mut take = |key: &str, max: usize, optional: bool| -> Option<()> {
        match given.get(key) {
            None if optional => {}
            value => {
                let text = text_within(value?, max)?;
                entry.insert(key.into(), json!(text));
            }
        }
        Some(())
    };
    take("description", 4_000, false)?;
    take("source", 10, false)?;
    take("root", 4_096, false)?;
    take("origin", 4_096, false)?;
    take("label", 400, false)?;
    take("sha256", 64, false)?;
    if !matches!(entry["source"].as_str(), Some("claudeCode" | "codex")) {
        return None;
    }
    let sha = entry["sha256"].as_str()?;
    if sha.len() != 64 || !sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let warnings = given.get("warnings")?.as_array()?;
    if warnings.len() > 100 || warnings.iter().any(|one| text_within(one, 2_000).is_none()) {
        return None;
    }
    entry.insert("warnings".into(), json!(warnings));
    for key in ["license", "compatibility"] {
        if let Some(value) = given.get(key) {
            entry.insert(key.into(), json!(text_within(value, 400)?));
        }
    }
    Some(Arriving {
        name: name.to_owned(),
        entry,
        skill_md: skill_md.to_owned(),
        files,
    })
}

/// `holds`: a copy that takes the skill for new is refused over any of it.
pub fn held(data_dir: &Path, name: &str) -> bool {
    let kept = ImportedSkills::new(data_dir.to_path_buf());
    kept.index().contains_key(name) || kept.dir().join(name).exists()
}

/// `folderDigest` of a folder this module has just written: every entry, each file with its executable bit and content.
fn digest(folder: &Path, prefix: &str, lines: &mut String) -> io::Result<()> {
    let mut names = Vec::new();
    for entry in fs::read_dir(folder)? {
        names.push(
            entry?
                .file_name()
                .into_string()
                .map_err(|_| io::ErrorKind::InvalidData)?,
        );
    }
    names.sort_by_cached_key(|name| name.encode_utf16().collect::<Vec<_>>());
    for name in names {
        let full = folder.join(&name);
        let path = format!("{prefix}{name}");
        let info = fs::symlink_metadata(&full)?;
        if info.is_dir() {
            lines.push_str(&format!("d {path}\n"));
            digest(&full, &format!("{path}/"), lines)?;
        } else if info.is_file() {
            let executable = info.permissions().mode() & 0o100 != 0;
            let bit = if executable { "x" } else { "-" };
            let hash = Sha256::digest(fs::read(&full)?);
            lines.push_str(&format!("f {bit} {path} {hash:x}\n"));
        } else {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    Ok(())
}

fn write_new(path: &Path, text: &str, executable: bool) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(if executable { 0o500 } else { 0o400 })
        .open(path)?;
    file.write_all(text.as_bytes())
}

fn real_directory(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path).is_err() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)?;
    }
    if fs::symlink_metadata(path)?.is_dir() {
        Ok(())
    } else {
        Err(io::ErrorKind::InvalidData.into())
    }
}

/// `writeStaged`: a file one disk cannot tell apart from another, or that lies under a file, stays out.
fn stage(folder: &Path, skill: &Arriving) -> io::Result<()> {
    fs::DirBuilder::new().mode(0o700).create(folder)?;
    write_new(&folder.join("SKILL.md"), &skill.skill_md, false)?;
    'files: for (path, content, executable) in &skill.files {
        let mut at = folder.to_path_buf();
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            at.push(part);
            if parts.peek().is_none() {
                break;
            }
            match fs::symlink_metadata(&at) {
                Ok(info) if info.is_dir() => {}
                Ok(_) => continue 'files,
                Err(_) => {
                    if fs::DirBuilder::new().mode(0o700).create(&at).is_err() {
                        continue 'files;
                    }
                }
            }
        }
        match write_new(&at, content, *executable) {
            Err(cause)
                if !matches!(
                    cause.kind(),
                    io::ErrorKind::AlreadyExists
                        | io::ErrorKind::NotADirectory
                        | io::ErrorKind::IsADirectory
                ) =>
            {
                return Err(cause);
            }
            _ => {}
        }
    }
    Ok(())
}

/// `storeImportedSkills` for one skill. `Ok(false)`, with nothing written, where the index is there but this server
/// cannot read all of it: writing it again would drop what it holds.
pub fn store(data_dir: &Path, skill: Arriving) -> io::Result<bool> {
    let kept = ImportedSkills::new(data_dir.to_path_buf());
    let index_path = data_dir.join("skill-state").join("imported-skills.json");
    let mut index = kept.index();
    let whole = match fs::read(&index_path) {
        Ok(bytes) => crate::json_input::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|value| value.as_object().map(|object| object.len() == index.len()))
            .unwrap_or(false),
        Err(cause) if cause.kind() == io::ErrorKind::NotFound => true,
        Err(cause) => return Err(cause),
    };
    if !whole || skill.name.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(false);
    }
    let folder = kept.dir();
    real_directory(&folder)?;
    let staging = folder.join(".staging");
    let _ = fs::remove_dir_all(&staging);
    real_directory(&staging)?;
    let done = (|| {
        let staged = staging.join("arriving");
        stage(&staged, &skill)?;
        let mut lines = String::new();
        digest(&staged, "", &mut lines)?;
        let target = folder.join(&skill.name);
        if fs::symlink_metadata(&target).is_ok() {
            fs::rename(&target, staging.join("replaced"))?;
        }
        fs::rename(&staged, &target)?;
        let mut entry = skill.entry;
        entry.insert("filesSha256".into(), json!(sha256(&lines)));
        entry.insert(
            "importedAt".into(),
            json!(crate::email::rules::iso_millis(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0.0, |since| since.as_millis() as f64),
            )),
        );
        let mut ordered = Map::new();
        for key in [
            "description",
            "source",
            "root",
            "origin",
            "label",
            "sha256",
            "warnings",
            "license",
            "compatibility",
            "filesSha256",
            "importedAt",
        ] {
            if let Some(value) = entry.shift_remove(key) {
                ordered.insert(key.into(), value);
            }
        }
        index.insert(skill.name.clone(), Value::Object(ordered));
        real_directory(&data_dir.join("skill-state"))?;
        let text = crate::webhooks::js_json::pretty(&Value::Object(index));
        write_atomic(&index_path, &format!("{text}\n"))?;
        Ok(true)
    })();
    let _ = fs::remove_dir_all(&staging);
    done
}

/// Each imported skill's record, as a move sends it, in the order of the index.
pub fn records(data_dir: &Path) -> Result<Vec<Value>, Unsupported> {
    let kept = ImportedSkills::new(data_dir.to_path_buf());
    let mut records = Vec::new();
    for (name, entry) in kept.index() {
        // A name of digits alone takes another place in JavaScript's key order.
        if name.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Unsupported);
        }
        let folder = kept.dir().join(&name);
        if fs::symlink_metadata(&folder).is_ok_and(|info| info.is_symlink()) {
            return Err(Unsupported);
        }
        let mut files = Files {
            skill_md: None,
            rest: Vec::new(),
        };
        if !walk(&folder, "", 0, &mut files)? {
            continue;
        }
        let Some(skill_md) = files.skill_md else {
            continue;
        };
        let mut entry: Map<String, Value> = entry.as_object().cloned().unwrap_or_default();
        entry.shift_remove("filesSha256");
        entry.shift_remove("importedAt");
        let rest: Vec<Value> = files
            .rest
            .iter()
            .map(|(path, content, executable)| {
                json!({"path": path, "content": content, "executable": executable})
            })
            .collect();
        records.push(json!({"name": name, "entry": entry, "skillMd": skill_md, "files": rest}));
    }
    Ok(records)
}

/// The record's item in a summary: `importedSkillHash` of it under `parts.files`.
pub fn item(record: &Value) -> Value {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let mut files: Vec<&Value> = record["files"].as_array().into_iter().flatten().collect();
    files.sort_by(|a, b| order(&text(&a["path"]), &text(&b["path"])));
    let mut lines = vec![format!("SKILL.md {}", sha256(&text(&record["skillMd"])))];
    lines.extend(files.iter().map(|file| {
        format!(
            "{} {} {}",
            if file["executable"] == true { "x" } else { "-" },
            text(&file["path"]),
            sha256(&text(&file["content"]))
        )
    }));
    let hash = sha256(&lines.join("\n"));
    let name = text(&record["name"]);
    let label: String = name.chars().take(200).collect();
    json!({"key": format!("imported-skill:{name}"), "kind": "imported-skill", "label": label, "id": name,
        "parts": {"files": &hash[..24]}})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn laid(dir: &Path, path: &str, text: &str) {
        let full = dir.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, text).unwrap();
    }

    #[test]
    fn a_skill_is_read_with_its_files_and_one_with_a_link_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let entry = json!({"description": "d", "source": "codex", "root": "r", "origin": "o", "label": "l",
            "sha256": "a".repeat(64), "filesSha256": "b".repeat(64), "importedAt": "now", "warnings": []});
        laid(
            dir.path(),
            "skill-state/imported-skills.json",
            &json!({"one": entry, "two": entry}).to_string(),
        );
        laid(dir.path(), "imported-skills/one/SKILL.md", "text");
        laid(dir.path(), "imported-skills/one/scripts/run.sh", "go");
        laid(dir.path(), "imported-skills/two/SKILL.md", "text");
        std::os::unix::fs::symlink("SKILL.md", dir.path().join("imported-skills/two/link"))
            .unwrap();
        let records = records(dir.path()).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(
            records[0]["files"],
            json!([{"path": "scripts/run.sh", "content": "go", "executable": false}])
        );
        assert!(records[0]["entry"].get("filesSha256").is_none());
    }

    fn record(path: &str) -> Value {
        json!({"name": "one", "skillMd": "text", "files": [{"path": path, "content": "go", "executable": true}],
            "entry": {"description": "d", "source": "codex", "root": "r", "origin": "o", "label": "l",
                "sha256": "a".repeat(64), "warnings": [], "extra": 1}})
    }

    #[test]
    fn a_skill_that_arrives_is_kept_as_one_this_computer_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        assert!(store(dir.path(), parse(&record("a/run.sh")).unwrap()).unwrap());
        assert!(store(dir.path(), parse(&record("a/run.sh")).unwrap()).unwrap());
        let kept = ImportedSkills::new(dir.path().to_path_buf());
        let entry = kept.index()["one"].clone();
        assert!(kept.intact("one", &entry));
        assert!(entry.get("extra").is_none());
        assert!(!dir.path().join("imported-skills/.staging").exists());
    }

    #[test]
    fn a_path_out_of_the_folder_is_refused_and_an_index_not_read_whole_is_left_alone() {
        for path in ["../x", "/x", "a//b", "a\\b", "c:x", "a/.", "nul.txt", "x "] {
            assert!(parse(&record(path)).is_none(), "{path}");
        }
        let dir = tempfile::tempdir().unwrap();
        laid(
            dir.path(),
            "skill-state/imported-skills.json",
            "{\"old\": 1}",
        );
        assert!(!store(dir.path(), parse(&record("x")).unwrap()).unwrap());
        assert!(!dir.path().join("imported-skills").exists());
    }

    #[test]
    fn paths_are_ordered_as_locale_compare_orders_them() {
        let mut paths = ["b", "B", "a/b", "a-b", "a_b", "a.b", "a1", "ab", "Ac"];
        paths.sort_by(|a, b| order(a, b));
        assert_eq!(
            paths,
            ["a_b", "a-b", "a.b", "a/b", "a1", "ab", "Ac", "b", "B"]
        );
    }
}
