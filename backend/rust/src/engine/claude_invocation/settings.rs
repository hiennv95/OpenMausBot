use super::tools::{self, DenyEntry};
use rustix::fs::{Mode, OFlags, open};
use serde_json::Value;
use std::{
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

const MAX_BYTES: u64 = 1024 * 1024;
#[cfg(target_os = "macos")]
const MANAGED: &str = "/Library/Application Support/ClaudeCode/managed-settings.json";
#[cfg(not(target_os = "macos"))]
const MANAGED: &str = "/etc/claude-code/managed-settings.json";

pub(super) fn may_deny_ask_user(cwd: &Path, home: &Path) -> bool {
    settings_may_deny(cwd, home, Path::new(MANAGED))
}

pub(super) fn tool_search_setting(cwd: &Path, home: &Path) -> Option<String> {
    let local = cwd
        .ancestors()
        .find_map(checkout_root)
        .filter(|root| root != home)
        .unwrap_or_else(|| cwd.to_owned());
    [
        local.join(".claude/settings.local.json"),
        cwd.join(".claude/settings.local.json"),
        cwd.join(".claude/settings.json"),
        home.join(".claude/settings.json"),
    ]
    .into_iter()
    .find_map(|path| {
        read_settings(&path).ok()?["env"]["ENABLE_TOOL_SEARCH"]
            .as_str()
            .map(str::to_owned)
    })
}

fn checkout_root(folder: &Path) -> Option<PathBuf> {
    let git = folder.join(".git");
    let metadata = fs::metadata(&git).ok()?;
    if metadata.is_file()
        && let Some(root) = linked_checkout_root(folder, &git)
    {
        return Some(root);
    }
    Some(folder.to_owned())
}

fn linked_checkout_root(folder: &Path, git: &Path) -> Option<PathBuf> {
    let pointer = String::from_utf8(read_bounded(git).ok()?).ok()?;
    let git_dir = pointer.lines().find_map(|line| {
        line.strip_prefix("gitdir:")
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
    })?;
    let worktree = resolve_git_path(&folder.join(git_dir));
    let common = String::from_utf8(read_bounded(&worktree.join("commondir")).ok()?).ok()?;
    let common = common.trim();
    if common.is_empty() {
        return None;
    }
    let common = resolve_git_path(&worktree.join(common));
    (common.file_name()? == ".git")
        .then(|| common.parent().map(Path::to_owned))
        .flatten()
}

fn resolve_git_path(path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other),
        }
    }
    resolved
}

fn settings_may_deny(cwd: &Path, home: &Path, managed: &Path) -> bool {
    cwd.ancestors().any(|folder| {
        file_may_deny(&folder.join(".claude/settings.json"))
            || file_may_deny(&folder.join(".claude/settings.local.json"))
    }) || file_may_deny(&home.join(".claude/settings.json"))
        || file_may_deny(managed)
        || drop_ins_may_deny(&managed.with_file_name("managed-settings.d"))
}

fn absent(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

fn drop_ins_may_deny(directory: &Path) -> bool {
    match fs::read_dir(directory) {
        Ok(mut entries) => entries.any(|entry| match entry {
            Ok(entry) => {
                entry.path().extension().is_some_and(|ext| ext == "json")
                    && file_may_deny(&entry.path())
            }
            Err(_) => true,
        }),
        Err(error) => !absent(&error),
    }
}

fn file_may_deny(path: &Path) -> bool {
    match read_settings(path) {
        Ok(settings) => match settings["permissions"].get("deny") {
            None => false,
            Some(Value::Array(entries)) => tools::may_deny_ask_user(
                entries
                    .iter()
                    .map(|value| match value {
                        Value::String(rule) => DenyEntry::Rule(rule.clone()),
                        _ => DenyEntry::NotAString,
                    })
                    .collect::<Vec<_>>()
                    .iter(),
            ),
            Some(_) => true,
        },
        Err(error) => !absent(&error),
    }
}

fn read_settings(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&read_bounded(path)?)?)
}

fn read_bounded(path: &Path) -> io::Result<Vec<u8>> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let file = fs::File::from(open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_search_reads_main_checkout_then_launch_folder_then_home() -> io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let main = fixture.path().join("main");
        let worktree = fixture.path().join("worktree");
        let cwd = worktree.join("nested");
        let home = fixture.path().join("home");
        let gitdir = main.join(".git/worktrees/linked");
        fs::create_dir_all(&gitdir)?;
        fs::create_dir_all(&cwd)?;
        fs::write(
            worktree.join(".git"),
            "gitdir: ../main/.git/worktrees/linked\n",
        )?;
        fs::write(gitdir.join("commondir"), "../..\n")?;
        let files = [
            (main.join(".claude/settings.local.json"), "false"),
            (cwd.join(".claude/settings.local.json"), "off"),
            (cwd.join(".claude/settings.json"), "auto:100"),
            (home.join(".claude/settings.json"), "0"),
        ];
        for (path, value) in &files {
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(
                path,
                format!(r#"{{"env":{{"ENABLE_TOOL_SEARCH":"{value}"}}}}"#),
            )?;
        }
        for (path, value) in files {
            assert_eq!(tool_search_setting(&cwd, &home).as_deref(), Some(value));
            fs::write(path, r#"{"env":{"ENABLE_TOOL_SEARCH":42}}"#)?;
        }
        assert_eq!(tool_search_setting(&cwd, &home), None);
        Ok(())
    }

    #[test]
    fn reads_project_home_and_managed_policy_with_conservative_errors() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let project = root.path().join("project");
        let cwd = project.join("nested");
        let home = root.path().join("home");
        let managed = root.path().join("managed-settings.json");
        let drop_ins = managed.with_file_name("managed-settings.d");
        fs::create_dir_all(&cwd)?;
        for directory in [
            project.join(".claude"),
            home.join(".claude"),
            drop_ins.clone(),
        ] {
            fs::create_dir_all(directory)?;
        }
        let check = || settings_may_deny(&cwd, &home, &managed);
        assert!(!check());
        for path in [
            project.join(".claude/settings.local.json"),
            home.join(".claude/settings.json"),
            managed.clone(),
            drop_ins.join("policy.json"),
        ] {
            fs::write(&path, r#"{"permissions":{"deny":["Read"]}}"#)?;
            assert!(!check());
            fs::write(&path, r#"{"permissions":{"deny":["mcp__ogb"]}}"#)?;
            assert!(check());
            fs::write(&path, b"{")?;
            assert!(check());
            fs::remove_file(path)?;
        }
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&managed)
                .status()?
                .success()
        );
        assert!(check());
        Ok(())
    }
}
