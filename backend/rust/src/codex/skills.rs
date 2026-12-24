//! `-c skills.config=[…]` selecting each SKILL.md a bot switched off, by absolute path: a `name` selector would also match
//! the same-named skills linked into the turn's `.agents/skills`. Pinned Node: `codexDisabledNativeSkillArgs` in `codex-guest.ts`.
use crate::engine::claude_invocation::Entries;
use std::path::{Path, PathBuf};

/// The native skills a bot has off: their names, and the SKILL.md files of imported ones.
#[derive(Debug, PartialEq, Default, Clone)]
pub struct Denied {
    pub names: Vec<String>,
    pub origins: Vec<String>,
}

impl Denied {
    /// A name is a folder name; a path that is not absolute selects nothing Codex could read.
    pub fn check(&self) -> Result<(), String> {
        let bad = |name: &String| {
            name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0'])
        };
        if let Some(name) = self.names.iter().find(|name| bad(name)) {
            return Err(format!(
                "The denied skill name {name:?} is not a folder name."
            ));
        }
        if let Some(path) = self
            .origins
            .iter()
            .find(|path| !Path::new(path).is_absolute() || path.contains('\0'))
        {
            return Err(format!("The denied skill path {path:?} is not absolute."));
        }
        Ok(())
    }
}

/// The folders Codex loads user and admin skills from, in its own order.
fn roots(env: &Entries<String>, fallback_home: &Path) -> Vec<PathBuf> {
    let home = env
        .get("HOME")
        .filter(|home| !home.is_empty())
        .map_or_else(|| fallback_home.to_owned(), PathBuf::from);
    let own = env
        .get("CODEX_HOME")
        .filter(|path| Path::new(path).is_absolute())
        .map_or_else(|| home.join(".codex"), PathBuf::from);
    vec![
        own.join("skills"),
        home.join(".agents/skills"),
        PathBuf::from("/etc/codex/skills"),
    ]
}

pub(super) fn args(denied: &Denied, env: &Entries<String>, fallback_home: &Path) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    let named = roots(env, fallback_home).into_iter().flat_map(|root| {
        denied.names.iter().map(move |name| {
            root.join(name)
                .join("SKILL.md")
                .to_string_lossy()
                .into_owned()
        })
    });
    for file in named.chain(denied.origins.iter().cloned()) {
        if !files.contains(&file) && std::fs::metadata(&file).is_ok_and(|meta| meta.is_file()) {
            files.push(file);
        }
    }
    if files.is_empty() {
        return Vec::new();
    }
    let tables: Vec<String> = files
        .iter()
        .map(|file| {
            format!(
                "{{path={},enabled=false}}",
                serde_json::to_string(file).unwrap_or_default()
            )
        })
        .collect();
    vec!["-c".into(), format!("skills.config=[{}]", tables.join(","))]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_skill_files_that_exist_are_switched_off_by_absolute_path() {
        let root = tempfile::tempdir().expect("dir");
        let home = root.path().join("home");
        std::fs::create_dir_all(home.join(".codex/skills/a")).expect("skills");
        std::fs::write(home.join(".codex/skills/a/SKILL.md"), "s").expect("skill");
        std::fs::create_dir_all(home.join(".agents/skills/b/SKILL.md"))
            .expect("a folder named like a file");
        let mut env = Entries::default();
        env.set("HOME", home.to_string_lossy().into_owned());
        let denied = Denied {
            names: vec!["a".into(), "b".into(), "gone".into()],
            origins: vec![
                home.join(".codex/skills/a/SKILL.md")
                    .to_string_lossy()
                    .into_owned(),
            ],
        };
        let args = args(&denied, &env, root.path());
        assert_eq!(args.len(), 2);
        assert_eq!(
            args[1],
            format!(
                "skills.config=[{{path={:?},enabled=false}}]",
                home.join(".codex/skills/a/SKILL.md").to_string_lossy()
            )
        );
        assert!(super::args(&Denied::default(), &env, root.path()).is_empty());
        assert!(
            Denied {
                names: vec!["../x".into()],
                origins: vec![]
            }
            .check()
            .is_err()
        );
        assert!(
            Denied {
                names: vec![],
                origins: vec!["rel/SKILL.md".into()]
            }
            .check()
            .is_err()
        );
    }
}
