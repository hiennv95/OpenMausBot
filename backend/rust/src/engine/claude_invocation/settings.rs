use super::tools::{self, DenyEntry};
use rustix::fs::{Mode, OFlags, open};
use serde_json::Value;
use std::{
    fs,
    io::{self, Read},
    path::Path,
};

const MAX_BYTES: u64 = 1024 * 1024;
#[cfg(target_os = "macos")]
const MANAGED: &str = "/Library/Application Support/ClaudeCode/managed-settings.json";
#[cfg(not(target_os = "macos"))]
const MANAGED: &str = "/etc/claude-code/managed-settings.json";

pub(super) fn may_deny_ask_user(cwd: &Path, home: &Path) -> bool {
    tools::may_deny_ask_user(&settings_deny(cwd, home))
}

/// `settingsDenyFiles` read as `denyList` reads each: the deny entries of the project files of `cwd` and each folder
/// above it, the person's own settings and the managed policy with its drop-ins. A file or drop-in folder that exists
/// but cannot be read is one entry that may deny anything.
pub fn settings_deny(cwd: &Path, home: &Path) -> Vec<DenyEntry> {
    deny_entries(cwd, home, Path::new(MANAGED))
}

fn deny_entries(cwd: &Path, home: &Path, managed: &Path) -> Vec<DenyEntry> {
    let mut entries: Vec<DenyEntry> = cwd
        .ancestors()
        .flat_map(|folder| {
            [
                folder.join(".claude/settings.json"),
                folder.join(".claude/settings.local.json"),
            ]
        })
        .chain([home.join(".claude/settings.json"), managed.to_owned()])
        .flat_map(|file| file_deny(&file))
        .collect();
    let drop_ins = managed.with_file_name("managed-settings.d");
    match fs::read_dir(&drop_ins).and_then(|listing| {
        listing
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<io::Result<Vec<_>>>()
    }) {
        Ok(mut names) => {
            names.sort();
            for name in names {
                if name.as_encoded_bytes().ends_with(b".json") {
                    entries.extend(file_deny(&drop_ins.join(name)));
                }
            }
        }
        Err(error) if absent(&error) => {}
        Err(_) => entries.push(DenyEntry::NotAString),
    }
    entries
}

fn absent(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

fn file_deny(path: &Path) -> Vec<DenyEntry> {
    match read_settings(path) {
        Ok(settings) => match settings["permissions"].get("deny") {
            None => Vec::new(),
            Some(Value::Array(entries)) => entries
                .iter()
                .map(|value| match value {
                    Value::String(rule) => DenyEntry::Rule(rule.clone()),
                    _ => DenyEntry::NotAString,
                })
                .collect(),
            Some(_) => vec![DenyEntry::NotAString],
        },
        Err(error) if absent(&error) => Vec::new(),
        Err(_) => vec![DenyEntry::NotAString],
    }
}

/// `claudeToolSearchSetting` without its fallback to the environment: `ENABLE_TOOL_SEARCH` from the first of the local,
/// project and person's own settings files that sets it to a string.
pub fn tool_search_setting(cwd: &Path, home: &Path) -> Option<String> {
    let local = local_settings_folder(cwd, home);
    let mut files = vec![local.join(".claude/settings.local.json")];
    if local != cwd {
        files.push(cwd.join(".claude/settings.local.json"));
    }
    files.push(cwd.join(".claude/settings.json"));
    files.push(home.join(".claude/settings.json"));
    files.iter().find_map(|file| {
        read_settings(file).ok()?["env"]["ENABLE_TOOL_SEARCH"]
            .as_str()
            .map(str::to_owned)
    })
}

fn small_file(path: &Path) -> Option<String> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_BYTES {
        return None;
    }
    String::from_utf8(read_bytes(path).ok()?).ok()
}

/// `checkoutRoot`: the main checkout of a folder holding `.git`, a worktree's `.git` file leading back through its
/// `commondir`.
fn checkout_root(folder: &Path) -> Option<std::path::PathBuf> {
    let git = folder.join(".git");
    if !fs::metadata(&git).ok()?.is_file() {
        return Some(folder.to_owned());
    }
    let text = small_file(&git).unwrap_or_default();
    let Some(git_dir) = text
        .lines()
        .find_map(|line| line.strip_prefix("gitdir:"))
        .map(super::js::trim)
        .filter(|dir| !dir.is_empty())
    else {
        return Some(folder.to_owned());
    };
    let worktree = lexical_join(folder, git_dir);
    let Some(common_dir) = small_file(&worktree.join("commondir"))
        .map(|text| super::js::trim(&text).to_owned())
        .filter(|dir| !dir.is_empty())
    else {
        return Some(folder.to_owned());
    };
    let common = lexical_join(&worktree, &common_dir);
    match (common.file_name(), common.parent()) {
        (Some(name), Some(parent)) if name == ".git" => Some(parent.to_owned()),
        _ => Some(folder.to_owned()),
    }
}

/// `path.resolve(base, path)` for an absolute `base`.
fn lexical_join(base: &Path, path: &str) -> std::path::PathBuf {
    use std::path::Component;
    let mut out = std::path::PathBuf::from("/");
    for component in base.join(path).components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::ParentDir => {
                out.pop();
            }
            Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
        }
    }
    out
}

fn local_settings_folder<'a>(cwd: &'a Path, home: &Path) -> std::borrow::Cow<'a, Path> {
    for folder in cwd.ancestors() {
        if let Some(root) = checkout_root(folder) {
            return if root == home {
                cwd.into()
            } else {
                root.into()
            };
        }
    }
    cwd.into()
}

fn read_settings(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&read_bytes(path)?)?)
}

fn read_bytes(path: &Path) -> io::Result<Vec<u8>> {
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
    Ok(serde_json::from_slice(&bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let check = || tools::may_deny_ask_user(&deny_entries(&cwd, &home, &managed));
        assert!(!check());
        fs::write(
            project.join(".claude/settings.json"),
            r#"{"permissions":{"deny":["Read", 7]}}"#,
        )?;
        assert_eq!(
            deny_entries(&cwd, &home, &managed),
            [DenyEntry::Rule("Read".into()), DenyEntry::NotAString]
        );
        fs::remove_file(project.join(".claude/settings.json"))?;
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

    #[test]
    fn tool_search_reads_local_over_project_over_home_and_finds_a_worktrees_checkout()
    -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("home");
        let main = root.path().join("main");
        let worktree = root.path().join("worktree");
        let cwd = worktree.join("nested");
        let admin = main.join(".git/worktrees/w");
        for directory in [&home.join(".claude"), &cwd.join(".claude"), &admin] {
            fs::create_dir_all(directory)?;
        }
        fs::create_dir_all(main.join(".claude"))?;
        fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", admin.display()),
        )?;
        fs::write(admin.join("commondir"), "../..\n")?;
        let setting = |value: &str| format!(r#"{{"env":{{"ENABLE_TOOL_SEARCH":{value}}}}}"#);
        assert_eq!(tool_search_setting(&cwd, &home), None);
        fs::write(home.join(".claude/settings.json"), setting(r#""false""#))?;
        assert_eq!(tool_search_setting(&cwd, &home).as_deref(), Some("false"));
        fs::write(cwd.join(".claude/settings.json"), setting("1"))?;
        assert_eq!(tool_search_setting(&cwd, &home).as_deref(), Some("false"));
        fs::write(cwd.join(".claude/settings.json"), setting(r#""auto:5""#))?;
        assert_eq!(tool_search_setting(&cwd, &home).as_deref(), Some("auto:5"));
        fs::write(cwd.join(".claude/settings.local.json"), setting(r#""off""#))?;
        assert_eq!(tool_search_setting(&cwd, &home).as_deref(), Some("off"));
        fs::write(main.join(".claude/settings.local.json"), setting(r#""0""#))?;
        assert_eq!(tool_search_setting(&cwd, &home).as_deref(), Some("0"));
        Ok(())
    }
}
