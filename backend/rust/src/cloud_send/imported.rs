//! The person's imported skills as a move lists and reads them. Pinned Node: `importedSkills` of server/cloud-send-kinds.ts.
//! What this server cannot be sure to read or order as Node does is refused.

use crate::skills::imported::ImportedSkills;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::fs;
use std::os::unix::fs::PermissionsExt;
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
