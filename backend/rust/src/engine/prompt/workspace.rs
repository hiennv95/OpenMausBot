use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::js;

#[derive(Clone, Debug, Default)]
pub struct PromptBot {
    pub id: String,
    pub thread_id: String,
    pub name: String,
    pub title: String,
    pub description: String,
    pub soul: String,
    pub section: String,
    pub default_bot: bool,
    pub chief_of_staff: bool,
    pub managed_sections: Vec<String>,
    pub hidden: bool,
    pub conversational: bool,
    pub cwd: Option<String>,
    pub memory_enabled: bool,
    /// Record fields that change the prompt in ways this builder does not reproduce.
    pub unsupported: Vec<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DepartmentPerson {
    pub name: String,
    pub lead: bool,
    pub role: String,
}

#[derive(Clone, Debug)]
pub struct OwnSkill {
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub learned: bool,
    pub model_invocable: bool,
    pub file: PathBuf,
}

#[derive(Clone, Debug, Default)]
pub struct PromptConfig {
    pub every_bot_rules: Option<String>,
    pub about_me: Option<String>,
    pub skill_authoring: bool,
    pub unsupported: Vec<&'static str>,
}

#[derive(Clone, Debug, Default)]
pub struct Departments {
    pub sections: Vec<String>,
    pub contexts: BTreeMap<String, String>,
    pub members: BTreeMap<String, Vec<DepartmentPerson>>,
    pub coordination: bool,
}

/// What a turn's prompt reads from a data directory.
#[derive(Clone, Debug, Default)]
pub struct PromptWorkspace {
    pub data_dir: PathBuf,
    pub bots: Vec<PromptBot>,
    pub config: PromptConfig,
    pub departments: Departments,
    pub team_memory: bool,
}

#[derive(Debug)]
pub enum LoadError {
    Io(PathBuf, io::Error),
    Json(PathBuf, serde_json::Error),
    Shape(&'static str),
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(path, error) => write!(f, "{}: {error}", path.display()),
            Self::Json(path, error) => write!(f, "{}: {error}", path.display()),
            Self::Shape(what) => write!(f, "unexpected shape: {what}"),
        }
    }
}

impl std::error::Error for LoadError {}

fn read_json(path: &Path) -> Result<Option<Value>, LoadError> {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|error| LoadError::Json(path.to_owned(), error)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(LoadError::Io(path.to_owned(), error)),
    }
}

fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn present(value: &Value, key: &str) -> bool {
    value.get(key).is_some_and(|field| !field.is_null())
}

impl PromptBot {
    pub fn from_record(record: &Value) -> Self {
        let default_bot = record.get("defaultBot").filter(|value| value.is_object());
        let mut unsupported = Vec::new();
        for (key, why) in [
            ("computer", "a chosen computer"),
            ("visibility", "bot visibility"),
            ("createdBy", "a Team Cloud owner"),
            ("reportsTo", "a Team Cloud owner"),
            ("cloudBackend", "a cloud computer"),
            ("connectorTools", "connected app tools"),
            ("mcpServers", "custom MCP servers"),
        ] {
            if present(record, key) {
                unsupported.push(why);
            }
        }
        if record
            .get("toolsOff")
            .and_then(Value::as_array)
            .is_some_and(|off| !off.is_empty())
        {
            unsupported.push("tools switched off");
        }
        if default_bot.is_some_and(|value| present(value, "person")) {
            unsupported.push("a Team Cloud member's MausBot");
        }
        if record.get("approvalMode").and_then(Value::as_str) == Some("full") {
            unsupported.push("Full access");
        }
        if record.get("browser").and_then(Value::as_bool) == Some(true) {
            unsupported.push("a browser setting");
        }
        Self {
            id: text(record, "id"),
            thread_id: text(record, "threadId"),
            name: text(record, "name"),
            title: text(record, "title"),
            description: text(record, "description"),
            soul: text(record, "soul"),
            section: text(record, "section"),
            default_bot: default_bot.is_some(),
            chief_of_staff: record.get("chiefOfStaff").and_then(Value::as_bool) == Some(true),
            managed_sections: record
                .get("managedSections")
                .and_then(Value::as_array)
                .map(|values| {
                    values
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            hidden: record.get("hidden").and_then(Value::as_bool) == Some(true),
            conversational: record.get("replyStyle").and_then(Value::as_str)
                == Some("conversational"),
            cwd: record
                .get("cwd")
                .and_then(Value::as_str)
                .filter(|cwd| !cwd.is_empty())
                .map(str::to_owned),
            memory_enabled: record.get("memoryEnabled").and_then(Value::as_bool) != Some(false),
            unsupported,
        }
    }
}

impl PromptConfig {
    pub fn from_record(record: &Value) -> Self {
        let features = record.get("features");
        let flag = |name: &str| features.and_then(|f| f.get(name)).and_then(Value::as_bool);
        let mut unsupported = Vec::new();
        if flag("skillsLibrary") == Some(true) {
            unsupported.push("the skills library");
        }
        for (key, why) in [
            ("composio", "connected apps"),
            ("mcpServers", "custom MCP servers"),
            ("box", "a cloud computer"),
            ("localVm", "a Local VM"),
        ] {
            if present(record, key) {
                unsupported.push(why);
            }
        }
        Self {
            every_bot_rules: record
                .get("everyBotRules")
                .and_then(Value::as_str)
                .map(str::to_owned),
            about_me: record
                .get("profile")
                .and_then(|profile| profile.get("aboutMe"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            skill_authoring: flag("skillAuthoring") != Some(false),
            unsupported,
        }
    }
}

impl Departments {
    pub fn from_record(record: &Value) -> Self {
        let key = |name: &str| js::section_key(name).to_owned();
        let sections = record
            .get("sections")
            .and_then(Value::as_array)
            .map(|values| {
                let mut seen = Vec::<String>::new();
                for name in values.iter().filter_map(Value::as_str).map(key) {
                    if !name.is_empty() && !seen.contains(&name) {
                        seen.push(name);
                    }
                }
                seen
            })
            .unwrap_or_default();
        let contexts = record
            .get("contexts")
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .filter_map(|(name, context)| {
                        Some((key(name), context.get("text")?.as_str()?.to_owned()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let members = record
            .get("members")
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .map(|(name, people)| {
                        let people = people
                            .as_array()
                            .map(|people| {
                                people
                                    .iter()
                                    .filter(|person| {
                                        person.get("name").is_some_and(Value::is_string)
                                    })
                                    .map(|person| DepartmentPerson {
                                        name: text(person, "name"),
                                        lead: person.get("lead").and_then(Value::as_bool)
                                            == Some(true),
                                        role: text(person, "role"),
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        (key(name), people)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let coordination = record
            .get("coordination")
            .and_then(|coordination| coordination.get("enabled"))
            .and_then(Value::as_bool)
            == Some(true);
        Self {
            sections,
            contexts,
            members,
            coordination,
        }
    }
}

impl PromptWorkspace {
    pub fn load(data_dir: &Path) -> Result<Self, LoadError> {
        let bots = read_json(&data_dir.join("bots.json"))?.unwrap_or(Value::Array(Vec::new()));
        let bots = bots
            .as_array()
            .ok_or(LoadError::Shape("bots.json is not an array"))?
            .iter()
            .map(PromptBot::from_record)
            .collect();
        let config = read_json(&data_dir.join("config.json"))?
            .map(|config| PromptConfig::from_record(&config))
            .unwrap_or_else(|| PromptConfig::from_record(&Value::Null));
        let departments = read_json(&data_dir.join("section-contexts.json"))?
            .map(|record| Departments::from_record(&record))
            .unwrap_or_default();
        Ok(Self {
            data_dir: data_dir.to_owned(),
            bots,
            config,
            departments,
            team_memory: data_dir.join("team-memory.json").exists(),
        })
    }

    pub fn bot(&self, id: &str) -> Option<&PromptBot> {
        self.bots.iter().find(|bot| bot.id == id)
    }

    pub fn workspace_dir(&self, bot_id: &str) -> PathBuf {
        self.data_dir.join("workspaces").join(bot_id)
    }

    pub fn memory_text(&self, bot_id: &str) -> Option<String> {
        fs::read_to_string(self.workspace_dir(bot_id).join("MEMORY.md")).ok()
    }

    pub fn has_memory_topics(&self, bot_id: &str) -> bool {
        fs::read_dir(self.workspace_dir(bot_id).join("memory"))
            .is_ok_and(|mut entries| entries.any(|entry| entry.is_ok()))
    }

    /// The bot's own skills in name order, from its protected manifest; a skill whose SKILL.md no longer matches its
    /// reviewed hash is listed as disabled.
    pub fn own_skills(&self, bot_id: &str) -> Result<Vec<OwnSkill>, LoadError> {
        let path = self
            .data_dir
            .join("skill-state")
            .join(bot_id)
            .join("skills.json");
        let Some(manifest) = read_json(&path)? else {
            return Ok(Vec::new());
        };
        let Some(entries) = manifest.as_object() else {
            return Ok(Vec::new());
        };
        let root = self.workspace_dir(bot_id).join("skills");
        let mut skills = Vec::new();
        for (name, entry) in entries {
            if !valid_skill_name(name) {
                continue;
            }
            if present(entry, "allBots") {
                return Err(LoadError::Shape("a skill shared with all bots"));
            }
            let directory = match entry.get("storageRevision").and_then(Value::as_str) {
                Some(revision) => root.join(".revisions").join(revision),
                None => root.join(name),
            };
            let file = directory.join("SKILL.md");
            let content = fs::read_to_string(&file).ok();
            let intact = content.as_deref().is_some_and(|content| {
                let digest = Sha256::digest(content.as_bytes());
                let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
                Some(hex.as_str()) == entry.get("sha256").and_then(Value::as_str)
            });
            let source = text(entry, "source");
            skills.push(OwnSkill {
                name: name.clone(),
                description: text(entry, "description"),
                enabled: entry.get("enabled").and_then(Value::as_bool) == Some(true) && intact,
                learned: source.starts_with("learn:") && present(entry, "appliedStageId"),
                model_invocable: !(intact
                    && content.as_deref().is_some_and(disables_model_invocation)),
                file,
            });
        }
        skills.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(skills)
    }
}

fn valid_skill_name(name: &str) -> bool {
    name.len() <= 64
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

fn disables_model_invocation(raw: &str) -> bool {
    let raw = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    let Some(rest) = raw
        .strip_prefix("---\n")
        .or_else(|| raw.strip_prefix("---\r\n"))
    else {
        return false;
    };
    for line in rest.lines() {
        if line == "---" {
            break;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if key.eq_ignore_ascii_case("disable-model-invocation") {
            let value = js::trim(value).trim_matches(|c| c == '"' || c == '\'');
            return matches!(value.to_ascii_lowercase().as_str(), "true" | "yes" | "1");
        }
    }
    false
}
