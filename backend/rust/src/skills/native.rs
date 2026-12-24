//! Skills an engine loads by itself (`server/native-skills.ts`, `native-skill-choices.ts` of pinned Node): the person's
//! Claude Code and Codex folders, the project's own skill folders, and each bot's switches for them.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use super::files::{
    entry_exists, is_inside, lexical, read_json, read_text_no_follow, resolve_through_links,
    sha256_hex, write_json,
};
use super::imported::ImportedSkills;
use super::md::{SKILL_FILE_MAX_BYTES, described, is_skill_name, is_truthy_flag, read_frontmatter};

/// Inside the VM a project's files are here.
pub const VM_WORKSPACE_GUEST: &str = "/workspace";

/// The engine a turn runs on, as far as which skill folders it loads by itself.
pub struct Engine {
    pub driver_kind: String,
    pub environment: Map<String, Value>,
}

#[derive(Clone)]
pub struct NativeSkill {
    pub name: String,
    pub description: String,
    pub folder: PathBuf,
    pub file: PathBuf,
    pub source: PathBuf,
    pub sha256: String,
    pub model_only: bool,
    pub disable_model_invocation: bool,
}

/// `supportsWorkspaceFiles`.
pub fn supports_workspace_files(driver_kind: &str) -> bool {
    ![
        "grok",
        "openai-compat",
        "minimax",
        "mistral",
        "cerebras",
        "groq",
        "greenference",
        "modelgo",
        "meta",
    ]
    .contains(&driver_kind)
}

fn engine_project_dir(driver_kind: &str) -> Option<&'static str> {
    match driver_kind {
        "claudeAgent" => Some(".claude/skills"),
        "codex" => Some(".agents/skills"),
        _ => None,
    }
}

/// `projectLevels`: the folder and each one above it up to the nearest git root, never the home folder.
fn project_levels(cwd: &Path, home: &Path, boundary: Option<&Path>) -> Vec<PathBuf> {
    let mut levels = Vec::new();
    let home = lexical(home);
    let mut at = lexical(cwd);
    while at != home {
        levels.push(at.clone());
        let parent = at.parent().map(Path::to_path_buf);
        if Some(at.as_path()) == boundary || entry_exists(&at.join(".git")) || parent.is_none() {
            break;
        }
        at = parent.expect("checked above");
    }
    levels
}

/// `readNativeSkill`: the folder may be a link, SKILL.md itself must be a plain file of a skill's size.
fn read_native(
    root: &Path,
    name: &str,
    model_only: bool,
    folder: Option<PathBuf>,
) -> Option<NativeSkill> {
    let folder = folder.unwrap_or_else(|| root.join(name));
    let file = folder.join("SKILL.md");
    let meta = fs::symlink_metadata(&file).ok()?;
    if !meta.is_file() || meta.len() > SKILL_FILE_MAX_BYTES {
        return None;
    }
    let text = read_text_no_follow(&file, None).filter(|text| !text.is_empty())?;
    let fm = read_frontmatter(&text);
    let not_invocable = fm
        .as_ref()
        .and_then(|fm| fm.fields.get("user-invocable"))
        .is_some_and(|value| ["false", "no", "off", "0"].contains(&value.to_lowercase().as_str()));
    if not_invocable && !model_only {
        return None;
    }
    let disable = is_truthy_flag(
        fm.as_ref()
            .and_then(|fm| fm.fields.get("disable-model-invocation"))
            .map(String::as_str),
    );
    Some(NativeSkill {
        name: name.to_owned(),
        description: described(&text, fm.as_ref()),
        folder,
        file,
        source: root.to_path_buf(),
        sha256: sha256_hex(text.as_bytes()),
        model_only: not_invocable,
        disable_model_invocation: disable,
    })
}

#[derive(Default)]
struct Filter {
    model_only: bool,
    outside: Option<PathBuf>,
    within: Option<PathBuf>,
    canonical: bool,
}

/// `skillsIn`: each skill in `roots`, the first of a name winning.
fn skills_in(roots: &[PathBuf], filter: &Filter) -> Vec<NativeSkill> {
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for root in roots {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| is_skill_name(name))
            .collect();
        names.sort();
        for name in names {
            if seen.contains(&name) {
                continue;
            }
            let real = (filter.outside.is_some() || filter.within.is_some())
                .then(|| resolve_through_links(&root.join(&name)));
            if let (Some(outside), Some(real)) = (&filter.outside, &real)
                && is_inside(real, outside)
            {
                continue;
            }
            if let (Some(within), Some(real)) = (&filter.within, &real)
                && !is_inside(real, within)
            {
                continue;
            }
            let canonical = filter.canonical.then(|| real.clone()).flatten();
            let Some(skill) = read_native(root, &name, filter.model_only, canonical) else {
                continue;
            };
            seen.push(name);
            out.push(skill);
        }
    }
    out
}

fn absolute(value: Option<&str>) -> Option<PathBuf> {
    value
        .filter(|value| Path::new(value).is_absolute())
        .map(PathBuf::from)
}

/// `nativeSkillFolders`: the person's folders an engine loads in place.
pub fn native_skill_folders(
    engine: &Engine,
    claude_user_skills: bool,
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<PathBuf> {
    let var = |key: &str| {
        engine
            .environment
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| env(key))
    };
    let home = absolute(engine.environment.get("HOME").and_then(Value::as_str))
        .unwrap_or_else(|| home.to_path_buf());
    match engine.driver_kind.as_str() {
        "claudeAgent" => {
            if var("OMB_CLAUDE_INHERIT_USER_CONFIG").as_deref() == Some("1") {
                let config = absolute(var("CLAUDE_CONFIG_DIR").as_deref())
                    .unwrap_or_else(|| home.join(".claude"));
                return vec![config.join("skills")];
            }
            if !claude_user_skills {
                return Vec::new();
            }
            let folder = home.join(".claude").join("skills");
            if fs::metadata(&folder).is_ok_and(|meta| meta.is_dir()) {
                vec![folder]
            } else {
                Vec::new()
            }
        }
        "codex" => {
            let own = absolute(var("CODEX_HOME").as_deref()).unwrap_or_else(|| home.join(".codex"));
            vec![
                own.join("skills"),
                home.join(".agents").join("skills"),
                PathBuf::from("/etc/codex/skills"),
            ]
        }
        _ => Vec::new(),
    }
}

/// `nativeSkills`: the person's own folder wins a name, then the nearer project folder.
pub fn native_skills(
    engine: &Engine,
    claude_user_skills: bool,
    cwd: Option<&Path>,
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<NativeSkill> {
    let mut roots = native_skill_folders(engine, claude_user_skills, home, env);
    if let (Some(dir), Some(cwd)) = (engine_project_dir(&engine.driver_kind), cwd) {
        roots.extend(
            project_levels(cwd, home, None)
                .into_iter()
                .map(|level| level.join(dir)),
        );
    }
    skills_in(&roots, &Filter::default())
}

const PROJECT_SKILL_DIRS: [&str; 3] = [".agents/skills", "agents/skills", ".claude/skills"];

/// `projectSkills`: what a project ships for any agent in the folders the engine does not load by itself.
pub fn project_skills(
    engine: &Engine,
    cwd: &Path,
    data_dir: &Path,
    home: &Path,
    vm_workspace: Option<&Path>,
) -> Vec<NativeSkill> {
    let real_data = resolve_through_links(data_dir);
    let real_cwd = resolve_through_links(cwd);
    let mut mount = None;
    if let Some(vm) = vm_workspace {
        let relative = lexical(vm)
            .strip_prefix(lexical(data_dir))
            .map(Path::to_path_buf)
            .ok();
        let candidate = match relative {
            Some(relative) => lexical(&real_data.join(relative)),
            None => lexical(vm),
        };
        if candidate == real_data
            || !is_inside(&candidate, &real_data)
            || resolve_through_links(vm) != candidate
            || !is_inside(&real_cwd, &candidate)
        {
            return Vec::new();
        }
        mount = Some(candidate);
    } else if is_inside(&real_cwd, &real_data) {
        return Vec::new();
    }
    let own = engine_project_dir(&engine.driver_kind);
    let dirs: Vec<&str> = PROJECT_SKILL_DIRS
        .into_iter()
        .filter(|dir| Some(*dir) != own)
        .collect();
    let start = if mount.is_some() {
        real_cwd.clone()
    } else {
        cwd.to_path_buf()
    };
    let levels = project_levels(&start, home, mount.as_deref());
    let in_repo = levels.iter().any(|level| entry_exists(&level.join(".git")));
    let used: Vec<PathBuf> = if in_repo {
        levels
    } else {
        levels.into_iter().take(1).collect()
    };
    let Some(top) = used.last().cloned() else {
        return Vec::new();
    };
    let roots: Vec<PathBuf> = used
        .iter()
        .flat_map(|level| dirs.iter().map(move |dir| level.join(dir)))
        .collect();
    skills_in(
        &roots,
        &Filter {
            model_only: true,
            outside: mount.is_none().then_some(real_data),
            within: Some(resolve_through_links(&top)),
            canonical: mount.is_some(),
        },
    )
}

/// `nativeSkillListing`; `projectSkillListing` with `origin` "project".
pub fn listing(skill: &NativeSkill, enabled: bool, origin: &str) -> Value {
    let mut out = Map::new();
    out.insert("name".into(), json!(skill.name));
    out.insert("description".into(), json!(skill.description));
    out.insert("enabled".into(), json!(enabled));
    out.insert("editable".into(), json!(false));
    out.insert("source".into(), json!(skill.source.to_string_lossy()));
    out.insert("sha256".into(), json!(skill.sha256));
    out.insert("importedAt".into(), json!(""));
    out.insert("warnings".into(), json!([]));
    out.insert("skippedFiles".into(), json!([]));
    out.insert("origin".into(), json!(origin));
    if skill.disable_model_invocation {
        out.insert("disableModelInvocation".into(), json!(true));
    }
    Value::Object(out)
}

pub fn read_file(skill: &NativeSkill) -> Option<String> {
    read_text_no_follow(&skill.file, None)
}

/// Each bot's switches for native skills, at `skill-state/<bot>/native-skills.json`.
pub struct NativeChoices {
    data_dir: PathBuf,
}

impl NativeChoices {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    fn path(&self, bot_id: &str) -> PathBuf {
        self.data_dir
            .join("skill-state")
            .join(bot_id)
            .join("native-skills.json")
    }

    /// A file that cannot be read counts as nothing switched off, so the bot keeps every skill.
    fn off(&self, bot_id: &str) -> Vec<String> {
        let mut off: Vec<String> = read_json(&self.path(bot_id))
            .and_then(|value| {
                value
                    .get("off")?
                    .as_array()?
                    .iter()
                    .map(|name| name.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
            })
            .unwrap_or_default()
            .into_iter()
            .filter(|name| is_skill_name(name))
            .collect();
        off.sort();
        off
    }

    /// `deniedNativeSkills(...).names`.
    pub fn denied(&self, bot_id: &str, imported: &ImportedSkills) -> Vec<String> {
        let mut names = self.off(bot_id);
        names.extend(imported.denied(bot_id).0);
        names.sort();
        names.dedup();
        names
    }

    /// `setNativeSkillEnabled`.
    pub fn set_enabled(
        &self,
        bot_id: &str,
        name: &str,
        enabled: bool,
        imported: &ImportedSkills,
    ) -> Result<(), String> {
        if !is_skill_name(name) {
            return Err(format!("invalid skill name \"{name}\""));
        }
        let mut off: Vec<String> = self
            .off(bot_id)
            .into_iter()
            .filter(|other| other != name)
            .collect();
        if !enabled {
            off.push(name.to_owned());
            off.sort();
        }
        write_json(&self.path(bot_id), &json!({ "off": off }))
            .map_err(|error| error.to_string())?;
        if enabled {
            imported.switch_back_on(bot_id, name);
        }
        Ok(())
    }
}
