use super::{PreviewError, safe_path, skill_sidecar_path};
use omb_backend::template_privacy::holds_credential;
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};

const FILES: usize = 30;
const FILE_BYTES: usize = 128 * 1024;
const BYTES: usize = 512 * 1024;
const DEPTH: usize = 6;
const SEED_FILES: usize = 100;
const SEED_FILE_BYTES: usize = 256 * 1024;
const SEED_BYTES: usize = 1024 * 1024;

/// Reads the files a skill lists beside its SKILL.md.
/// Security: only plain relative paths inside the skill's folder, text without a credential, within pinned Node
/// 7e949472's limits (`shared/skill-files.ts`); one bad file refuses the whole package.
pub(super) fn read_listed<C: AsRef<str>>(
    skill: &str,
    listed: &[String],
    mut read: impl FnMut(&str, usize) -> Result<C, PreviewError>,
) -> Result<Vec<(String, C)>, PreviewError> {
    if listed.len() > FILES {
        return Err(PreviewError::TooLarge);
    }
    let mut seen = HashSet::new();
    let mut bytes = 0;
    let mut files = Vec::with_capacity(listed.len());
    for path in listed {
        if safe_path(path) != Some(path.as_str())
            || path.split('/').count() > DEPTH
            || !skill_sidecar_path(path)
            || !seen.insert(path.to_lowercase())
        {
            return Err(PreviewError::Invalid);
        }
        let content = read(&format!("skills/{skill}/{path}"), FILE_BYTES + 1)?;
        let text = content.as_ref();
        if text.len() > FILE_BYTES || text.contains(['\0', '\u{fffd}']) || holds_credential(text) {
            return Err(PreviewError::Invalid);
        }
        bytes += text.len();
        if bytes > BYTES {
            return Err(PreviewError::TooLarge);
        }
        files.push((path.clone(), content));
    }
    Ok(files)
}

/// A bot's starter notes: `MEMORY.md` and `memory/<topic>.md`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Seed {
    pub memory: BTreeMap<String, String>,
}

impl Seed {
    pub(super) fn check(&self) -> Result<(), PreviewError> {
        let total: usize = self.memory.values().map(String::len).sum();
        if self.memory.len() > SEED_FILES
            || total > SEED_BYTES
            || self
                .memory
                .iter()
                .any(|(path, text)| !seed_path(path) || text.len() > SEED_FILE_BYTES)
        {
            return Err(PreviewError::Invalid);
        }
        Ok(())
    }
}

fn seed_path(path: &str) -> bool {
    let word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    path == "MEMORY.md"
        || path
            .strip_prefix("memory/")
            .and_then(|name| name.strip_suffix(".md"))
            .is_some_and(|stem| {
                (1..=200).contains(&stem.len())
                    && stem.bytes().next().is_some_and(word)
                    && stem
                        .bytes()
                        .all(|byte| word(byte) || matches!(byte, b' ' | b'.' | b'-'))
            })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(paths: &[&str], content: &str) -> Result<Vec<(String, String)>, PreviewError> {
        let paths: Vec<_> = paths.iter().map(|path| (*path).to_owned()).collect();
        read_listed("probe", &paths, |path, _| {
            assert!(path.starts_with("skills/probe/"));
            Ok(content.to_owned())
        })
    }

    #[test]
    fn only_plain_paths_inside_the_skill_are_read() {
        assert_eq!(
            listed(&["scripts/run.sh", "notes.md"], "ok").unwrap().len(),
            2
        );
        for path in [
            "../SKILL.md",
            "a/../../x.md",
            "/etc/passwd",
            "./a.md",
            "a//b.md",
            ".env",
            "a/.git/config",
            "node_modules/x.js",
            "SKILL.md",
            "a/skill.md",
            "aux.txt",
            "id_rsa",
            "keys/server.pem",
            "secrets.json",
            "a\\b.md",
            "a/b/c/d/e/f/g.md",
            "",
        ] {
            assert!(listed(&[path], "ok").is_err(), "accepted {path:?}");
        }
        assert!(listed(&["A.md", "a.md"], "ok").is_err());
    }

    #[test]
    fn contents_and_sizes_are_limited() {
        let key = format!("token = ghp_{}", "a".repeat(36));
        for content in ["nul \0", "bad \u{fffd}", key.as_str()] {
            assert!(listed(&["a.md"], content).is_err(), "accepted {content:?}");
        }
        assert!(listed(&["a.md"], &"x".repeat(FILE_BYTES)).is_ok());
        assert!(listed(&["a.md"], &"x".repeat(FILE_BYTES + 1)).is_err());
        let names: Vec<_> = (0..=FILES).map(|n| format!("f{n}.md")).collect();
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        assert!(listed(&names[..FILES], "x").is_ok());
        assert!(listed(&names, "x").is_err());
        assert!(listed(&names[..4], &"x".repeat(FILE_BYTES)).is_ok());
        assert!(listed(&names[..5], &"x".repeat(FILE_BYTES)).is_err());
    }

    #[test]
    fn seed_notes_are_memory_files_within_the_limits() {
        let seed = |entries: Vec<(String, String)>| Seed {
            memory: entries.into_iter().collect(),
        };
        for path in ["MEMORY.md", "memory/clients.md", "memory/a b.c-d_1.md"] {
            assert!(
                seed(vec![(path.into(), "x".into())]).check().is_ok(),
                "{path}"
            );
        }
        for path in [
            "memory/../SOUL.md",
            "memory/logs/2026-12-23.md",
            "memory/.hidden.md",
            "memory/.md",
            "memory/note.txt",
            "../MEMORY.md",
            "notes.md",
        ] {
            assert!(
                seed(vec![(path.into(), "x".into())]).check().is_err(),
                "{path}"
            );
        }
        assert!(
            seed(vec![("MEMORY.md".into(), "x".repeat(SEED_FILE_BYTES + 1))])
                .check()
                .is_err()
        );
        let many = |count: usize, size: usize| {
            seed(
                (0..count)
                    .map(|n| (format!("memory/t{n}.md"), "x".repeat(size)))
                    .collect(),
            )
        };
        assert!(many(SEED_FILES, 1).check().is_ok());
        assert!(many(SEED_FILES + 1, 1).check().is_err());
        assert!(many(5, SEED_FILE_BYTES).check().is_err());
    }
}
