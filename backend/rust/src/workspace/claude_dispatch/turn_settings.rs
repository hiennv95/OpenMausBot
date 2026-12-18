use crate::workspace::folder;
use rustix::fs::{AtFlags, Dir, FileType, Mode, openat, readlinkat, statat, symlinkat, unlinkat};
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::{
    fs::{self, File},
    io,
    path::{Component, Path, PathBuf},
};

const STATE_BYTES: usize = 1024 * 1024;
const USER_SKILLS: &str = "claude-user-skills";

fn skill_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

fn open_dir(dir: &File, name: &str) -> io::Result<File> {
    Ok(File::from(openat(dir, name, folder::DIR, Mode::empty())?))
}

fn skill_state(root: &File, bot_id: &str, name: &str) -> Option<serde_json::Map<String, Value>> {
    let bot = open_dir(&open_dir(root, "skill-state").ok()?, bot_id).ok()?;
    match serde_json::from_slice(&folder::read(&bot, name, STATE_BYTES).ok()?).ok()? {
        Value::Object(fields) => Some(fields),
        _ => None,
    }
}

fn strings(value: &Value) -> Option<Vec<String>> {
    value
        .as_array()?
        .iter()
        .map(|item| item.as_str().map(str::to_owned))
        .collect()
}

fn sha256_hex(value: &Value) -> bool {
    value.as_str().is_some_and(|text| {
        text.len() == 64
            && text
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

/// `disabledNativeSkillNames`: the bot's own native-skill switches and the imported skills it switched off or removed,
/// each file that does not match its schema counting as nothing switched off.
pub(super) fn disabled_native_skills(root: &File, bot_id: &str) -> Vec<String> {
    let native = skill_state(root, bot_id, "native-skills.json")
        .and_then(|fields| strings(fields.get("off")?));
    let imported = skill_state(root, bot_id, "imported-skills.json").and_then(|fields| {
        let on_ok = fields
            .get("on")
            .is_none_or(|on| on.as_object().is_some_and(|on| on.values().all(sha256_hex)));
        let listed_ok = fields
            .get("listed")
            .is_none_or(|listed| strings(listed).is_some());
        (on_ok && listed_ok).then_some(())?;
        strings(fields.get("off")?)
    });
    let removed = skill_state(root, bot_id, "imported-skills-removed.json")
        .and_then(|fields| fields.get("removed").map_or(Some(Vec::new()), strings));
    let mut names: Vec<String> = [native, imported, removed]
        .into_iter()
        .flatten()
        .flatten()
        .filter(|name| skill_name(name))
        .collect();
    names.sort();
    names.dedup();
    names
}

/// `path.resolve` of an absolute path; a relative one is left as it is.
fn resolved(path: &Path) -> PathBuf {
    if !path.is_absolute() {
        return path.to_owned();
    }
    let mut out = PathBuf::from("/");
    for component in path.components() {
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

fn is_link(dir: &File, name: &str) -> bool {
    statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
        .is_ok_and(|stat| FileType::from_raw_mode(stat.st_mode) == FileType::Symlink)
}

/// `dropLink`: removes a link and only a link.
fn drop_link(dir: &File, name: &str) {
    if is_link(dir, name) {
        let _ = unlinkat(dir, name, AtFlags::empty());
    }
}

fn rmdir(dir: &File, name: &str) {
    let _ = unlinkat(dir, name, AtFlags::REMOVEDIR);
}

fn entries(dir: &File) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name != "." && name != ".." {
            names.push(name);
        }
    }
    Ok(names)
}

/// `forgetClaudeUserSkillsDir`: the links and their folders, never what they point to.
fn forget(root: &File) {
    let Ok(skills_root) = open_dir(root, USER_SKILLS) else {
        return;
    };
    if let Ok(claude) = open_dir(&skills_root, ".claude") {
        drop_link(&claude, "skills");
    }
    if let Ok(per_project) = open_dir(&skills_root, "for") {
        for project in entries(&per_project).unwrap_or_default() {
            let Ok(project_dir) = open_dir(&per_project, &project) else {
                continue;
            };
            if let Ok(claude) = open_dir(&project_dir, ".claude") {
                if let Ok(skills) = open_dir(&claude, "skills") {
                    for entry in entries(&skills).unwrap_or_default() {
                        drop_link(&skills, &entry);
                    }
                }
                rmdir(&claude, "skills");
            }
            rmdir(&project_dir, ".claude");
            rmdir(&per_project, &project);
        }
        rmdir(&skills_root, "for");
    }
    rmdir(&skills_root, ".claude");
    rmdir(root, USER_SKILLS);
}

/// `settingsTurnFields`' `userSkillsDir`: with `features.claudeUserSkills` on, a folder in the data directory whose
/// `.claude/skills` links to the person's own `~/.claude/skills`, leaving out each skill the turn folder's project ships
/// under the same name. With it off, the links are removed.
pub(super) fn user_skills_dir(
    root: &File,
    data_dir: &Path,
    config: &Value,
    home: &Path,
    cwd: Option<&Path>,
) -> Option<String> {
    if config["features"]["claudeUserSkills"] != true {
        forget(root);
        return None;
    }
    let source = home.join(".claude").join("skills");
    if !fs::metadata(&source).ok()?.is_dir() {
        return None;
    }
    let shadowed: Vec<String> = cwd
        .and_then(|cwd| fs::read_dir(cwd.join(".claude").join("skills")).ok())
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.') && source.join(name).exists())
        .collect();
    let skills_root = folder::ensure_private_dir(root, USER_SKILLS).ok()?;
    let mut path = data_dir.join(USER_SKILLS);
    if let (Some(cwd), false) = (cwd, shadowed.is_empty()) {
        let digest = Sha1::digest(resolved(cwd).as_os_str().as_encoded_bytes());
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        let project = folder::ensure_private_dir(
            &folder::ensure_private_dir(&skills_root, "for").ok()?,
            &hex[..12],
        )
        .ok()?;
        let skills = folder::ensure_private_dir(
            &folder::ensure_private_dir(&project, ".claude").ok()?,
            "skills",
        )
        .ok()?;
        let wanted: Vec<String> = fs::read_dir(&source)
            .ok()?
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| !name.starts_with('.') && !shadowed.contains(name))
            .collect();
        for entry in entries(&skills).ok()? {
            let target = readlinkat(&skills, entry.as_str(), Vec::new())
                .map(|target| PathBuf::from(target.to_string_lossy().into_owned()))
                .unwrap_or_default();
            if !wanted.contains(&entry) || resolved(&target) != resolved(&source.join(&entry)) {
                drop_link(&skills, &entry);
            }
        }
        for name in &wanted {
            if statat(&skills, name.as_str(), AtFlags::SYMLINK_NOFOLLOW).is_err() {
                symlinkat(source.join(name), &skills, name.as_str()).ok()?;
            }
        }
        path.push("for");
        path.push(&hex[..12]);
        return path.into_os_string().into_string().ok();
    }
    let claude = folder::ensure_private_dir(&skills_root, ".claude").ok()?;
    let current = readlinkat(&claude, "skills", Vec::new())
        .ok()
        .map(|target| resolved(Path::new(&*target.to_string_lossy())));
    if current.as_deref() != Some(resolved(&source).as_path()) {
        drop_link(&claude, "skills");
        symlinkat(&source, &claude, "skills").ok()?;
    }
    path.into_os_string().into_string().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn root(path: &Path) -> File {
        File::from(rustix::fs::open(path, folder::DIR, Mode::empty()).unwrap())
    }

    #[test]
    fn disabled_native_skills_merge_the_three_switch_files_as_node_reads_them() -> io::Result<()> {
        let data = tempfile::tempdir()?;
        let state = data.path().join("skill-state/bot");
        fs::create_dir_all(&state)?;
        let dir = root(data.path());
        assert!(disabled_native_skills(&dir, "bot").is_empty());
        fs::write(
            state.join("native-skills.json"),
            r#"{"off":["zeta","Bad Name","alpha"]}"#,
        )?;
        fs::write(
            state.join("imported-skills.json"),
            r#"{"off":["alpha","beta"],"on":{"x":"0000000000000000000000000000000000000000000000000000000000000000"}}"#,
        )?;
        fs::write(
            state.join("imported-skills-removed.json"),
            r#"{"removed":["gamma"]}"#,
        )?;
        assert_eq!(
            disabled_native_skills(&dir, "bot"),
            ["alpha", "beta", "gamma", "zeta"]
        );
        fs::write(
            state.join("imported-skills.json"),
            r#"{"off":["beta"],"on":{"x":"short"}}"#,
        )?;
        fs::write(state.join("native-skills.json"), r#"{"off":["zeta",1]}"#)?;
        assert_eq!(disabled_native_skills(&dir, "bot"), ["gamma"]);
        Ok(())
    }

    #[test]
    fn two_bots_keep_their_own_switched_off_skills_and_denied_tools() -> io::Result<()> {
        use omb_backend::engine::claude_invocation::{DenyEntry, settings_deny};
        let data = tempfile::tempdir()?;
        let home = tempfile::tempdir()?;
        let dir = root(data.path());
        for (bot, off) in [("first", "alpha"), ("second", "beta")] {
            let state = data.path().join("skill-state").join(bot);
            fs::create_dir_all(&state)?;
            fs::write(
                state.join("native-skills.json"),
                format!(r#"{{"off":["{off}"]}}"#),
            )?;
        }
        assert_eq!(disabled_native_skills(&dir, "first"), ["alpha"]);
        assert_eq!(disabled_native_skills(&dir, "second"), ["beta"]);
        assert!(disabled_native_skills(&dir, "third").is_empty());

        let projects = tempfile::tempdir()?;
        for (bot, rule) in [("first", "Bash(rm:*)"), ("second", "WebFetch")] {
            let settings = projects.path().join(bot).join(".claude");
            fs::create_dir_all(&settings)?;
            fs::write(
                settings.join("settings.json"),
                format!(r#"{{"permissions":{{"deny":["{rule}"]}}}}"#),
            )?;
        }
        let denied = |bot: &str| settings_deny(&projects.path().join(bot), home.path());
        assert!(denied("first").contains(&DenyEntry::Rule("Bash(rm:*)".into())));
        assert!(!denied("first").contains(&DenyEntry::Rule("WebFetch".into())));
        assert!(denied("second").contains(&DenyEntry::Rule("WebFetch".into())));
        assert!(!denied("second").contains(&DenyEntry::Rule("Bash(rm:*)".into())));
        Ok(())
    }

    #[test]
    fn user_skills_link_the_persons_folder_leave_out_shadowed_names_and_go_when_off()
    -> io::Result<()> {
        let data = tempfile::tempdir()?;
        let home = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let source = home.path().join(".claude/skills");
        for name in ["mine", "shared"] {
            fs::create_dir_all(source.join(name))?;
        }
        let dir = root(data.path());
        let on = json!({"features": {"claudeUserSkills": true}});
        let linked = user_skills_dir(&dir, data.path(), &on, home.path(), Some(project.path()));
        let expected = data.path().join(USER_SKILLS);
        assert_eq!(linked.as_deref(), expected.to_str());
        assert_eq!(fs::read_link(expected.join(".claude/skills"))?, source);

        fs::create_dir_all(project.path().join(".claude/skills/shared"))?;
        let linked = user_skills_dir(&dir, data.path(), &on, home.path(), Some(project.path()))
            .expect("a per-project folder");
        let skills = Path::new(&linked).join(".claude/skills");
        assert_eq!(fs::read_link(skills.join("mine"))?, source.join("mine"));
        assert!(fs::symlink_metadata(skills.join("shared")).is_err());

        assert_eq!(
            user_skills_dir(
                &dir,
                data.path(),
                &json!({}),
                home.path(),
                Some(project.path())
            ),
            None
        );
        assert!(!expected.exists());
        assert!(source.join("mine").is_dir());
        Ok(())
    }
}
