//! Skills shared across the workspace (`server/workspace-skills.ts` of pinned Node): the copies in
//! `<data>/workspace-skills`, each scoped to every bot, some departments, some bots or some devices, and the folders on
//! this computer linked in whole.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::files::{read_json, read_text_no_follow, write_json};
use super::md::{
    SKILL_FILE_MAX_BYTES, described, is_skill_name, is_truthy_flag, read_frontmatter,
    scan_skill_text,
};
use crate::memory::store::locale_compare;

/// What a scope rule needs of a bot.
pub struct ScopeBot<'a> {
    pub id: &'a str,
    pub section: Option<&'a str>,
    pub device_ids: &'a [String],
}

#[derive(Clone)]
pub struct Scope {
    pub all_bots: bool,
    pub departments: Vec<String>,
    pub bots: Vec<String>,
    pub devices: Vec<String>,
}

fn sorted_unique(value: Option<&Value>) -> Vec<String> {
    let mut items: Vec<String> = value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|item| crate::js_data::trim(item).to_owned())
        .filter(|item| !item.is_empty())
        .collect();
    items.sort_by(|a, b| locale_compare(a, b));
    items.dedup();
    items
}

impl Scope {
    /// `normalizeSkillScope` of a stored scope; a missing one is every bot.
    fn normalize(raw: Option<&Value>) -> Self {
        let Some(raw) = raw else {
            return Self {
                all_bots: true,
                departments: Vec::new(),
                bots: Vec::new(),
                devices: Vec::new(),
            };
        };
        let all_bots = raw
            .get("allBots")
            .is_none_or(|all| all == &Value::Bool(true));
        if all_bots {
            return Self {
                all_bots,
                departments: Vec::new(),
                bots: Vec::new(),
                devices: Vec::new(),
            };
        }
        Self {
            all_bots,
            departments: sorted_unique(raw.get("departments")),
            bots: sorted_unique(raw.get("bots")),
            devices: sorted_unique(raw.get("devices")),
        }
    }

    /// `skillInScopeForBot`.
    pub fn includes(&self, bot: &ScopeBot) -> bool {
        if self.all_bots {
            return true;
        }
        let section = bot
            .section
            .map(crate::js_data::trim)
            .filter(|section| !section.is_empty());
        if section.is_some_and(|section| self.departments.iter().any(|one| one == section)) {
            return true;
        }
        if self.bots.iter().any(|one| one == bot.id) {
            return true;
        }
        !self.devices.is_empty() && bot.device_ids.iter().any(|id| self.devices.contains(id))
    }
}

fn valid_scope(raw: Option<&Value>) -> bool {
    let Some(raw) = raw else {
        return true;
    };
    let Some(raw) = raw.as_object() else {
        return false;
    };
    let list = |key: &str| {
        raw.get(key).is_none_or(|items| {
            items
                .as_array()
                .is_some_and(|items| items.iter().all(Value::is_string))
        })
    };
    raw.get("allBots").is_none_or(Value::is_boolean)
        && list("departments")
        && list("bots")
        && list("devices")
}

fn sha_like(value: Option<&Value>) -> bool {
    static SHA: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[a-f0-9]{64}\z").expect("sha256"));
    value
        .and_then(Value::as_str)
        .is_some_and(|text| SHA.is_match(text))
}

const SOURCE_KINDS: [&str; 11] = [
    "claudeCode",
    "hermes",
    "codex",
    "openclaw",
    "agents",
    "cursor",
    "github",
    "local",
    "created",
    "linked",
    "bot",
];

/// `workspaceEntrySchema`: the entry with its defaults, in the schema's key order; None when it does not parse.
fn normalize_entry(entry: &Value) -> Option<Map<String, Value>> {
    let entry = entry.as_object()?;
    let strings = |key: &str| {
        entry.get(key).is_none_or(|items| {
            items
                .as_array()
                .is_some_and(|items| items.iter().all(Value::is_string))
        })
    };
    let mut out = Map::new();
    for key in ["name", "description", "source"] {
        out.insert(key.into(), json!(entry.get(key)?.as_str()?));
    }
    match entry.get("sourceKind") {
        None => out.insert("sourceKind".into(), json!("local")),
        Some(kind) => out.insert(
            "sourceKind".into(),
            json!(kind.as_str().filter(|kind| SOURCE_KINDS.contains(kind))?),
        ),
    };
    if !sha_like(entry.get("sha256")) {
        return None;
    }
    out.insert("sha256".into(), entry["sha256"].clone());
    if !strings("files") {
        return None;
    }
    out.insert(
        "files".into(),
        entry.get("files").cloned().unwrap_or_else(|| json!([])),
    );
    if let Some(sha) = entry.get("filesSha256") {
        if !sha_like(Some(sha)) {
            return None;
        }
        out.insert("filesSha256".into(), sha.clone());
    }
    out.insert(
        "importedAt".into(),
        json!(entry.get("importedAt")?.as_str()?),
    );
    match entry.get("enabled") {
        None => out.insert("enabled".into(), json!(true)),
        Some(enabled) => out.insert("enabled".into(), json!(enabled.as_bool()?)),
    };
    if !valid_scope(entry.get("scope")) {
        return None;
    }
    let scope = entry.get("scope").map_or_else(
        || json!({ "allBots": true, "departments": [], "bots": [] }),
        |scope| {
            let mut kept = Map::new();
            kept.insert(
                "allBots".into(),
                scope.get("allBots").cloned().unwrap_or(json!(true)),
            );
            kept.insert(
                "departments".into(),
                scope.get("departments").cloned().unwrap_or(json!([])),
            );
            kept.insert(
                "bots".into(),
                scope.get("bots").cloned().unwrap_or(json!([])),
            );
            if let Some(devices) = scope.get("devices") {
                kept.insert("devices".into(), devices.clone());
            }
            Value::Object(kept)
        },
    );
    out.insert("scope".into(), scope);
    for key in ["botOff", "warnings"] {
        if !strings(key) {
            return None;
        }
        out.insert(
            key.into(),
            entry.get(key).cloned().unwrap_or_else(|| json!([])),
        );
    }
    if let Some(plugin) = entry.get("plugin") {
        let kept = plugin.as_object().and_then(|plugin| {
            let mut kept = Map::new();
            kept.insert("name".into(), json!(plugin.get("name")?.as_str()?));
            if let Some(version) = plugin.get("version") {
                kept.insert("version".into(), json!(version.as_str()?));
            }
            Some(Value::Object(kept))
        });
        if let Some(kept) = kept {
            out.insert("plugin".into(), kept);
        }
    }
    Some(out)
}

fn strings_of(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn model_off(file: &Path) -> bool {
    read_text_no_follow(file, Some(SKILL_FILE_MAX_BYTES)).is_some_and(|text| {
        is_truthy_flag(
            read_frontmatter(&text)
                .as_ref()
                .and_then(|fm| fm.fields.get("disable-model-invocation"))
                .map(String::as_str),
        )
    })
}

/// One skill found in a linked folder.
pub struct LinkedSkill {
    pub id: String,
    pub name: String,
    pub description: String,
    pub source: String,
    pub enabled: bool,
    pub scope: Scope,
    pub bot_off: Vec<String>,
    pub warnings: Vec<String>,
    pub disk_path: String,
    pub imported_at: String,
}

pub struct WorkspaceSkills {
    data_dir: PathBuf,
}

impl WorkspaceSkills {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    fn root(&self) -> PathBuf {
        self.data_dir.join("workspace-skills")
    }

    pub fn skill_dir(&self, name: &str) -> PathBuf {
        self.root().join("skills").join(name)
    }

    /// `readWorkspaceIndex`: empty when the index cannot be trusted.
    pub fn index(&self) -> Map<String, Value> {
        let Some(Value::Object(parsed)) = read_json(&self.root().join("index.json")) else {
            return Map::new();
        };
        let mut out = Map::new();
        for (name, entry) in parsed {
            let Some(entry) = normalize_entry(&entry) else {
                return Map::new();
            };
            if is_skill_name(&name) {
                out.insert(name, Value::Object(entry));
            }
        }
        out
    }

    fn linked_folders(&self) -> Vec<Value> {
        let Some(Value::Array(folders)) = read_json(&self.root().join("linked-folders.json"))
        else {
            return Vec::new();
        };
        let valid = folders.iter().all(|folder| {
            ["id", "label", "path"].iter().all(|key| {
                folder
                    .get(*key)
                    .and_then(Value::as_str)
                    .is_some_and(|text| !text.is_empty())
            }) && valid_scope(folder.get("scope"))
        });
        if valid { folders } else { Vec::new() }
    }

    fn linked_overrides(&self) -> Map<String, Value> {
        let Some(Value::Object(overrides)) = read_json(&self.root().join("linked-overrides.json"))
        else {
            return Map::new();
        };
        let valid = overrides.values().all(|item| {
            item.as_object().is_some_and(|item| {
                item.get("enabled").is_none_or(Value::is_boolean)
                    && item.get("botOff").is_none_or(|off| {
                        off.as_array()
                            .is_some_and(|off| off.iter().all(Value::is_string))
                    })
            })
        });
        if valid { overrides } else { Map::new() }
    }

    /// `scanLinkedFolderItems`.
    pub fn linked(&self) -> Vec<LinkedSkill> {
        let overrides = self.linked_overrides();
        let mut skills = Vec::new();
        for folder in self.linked_folders() {
            let path = folder["path"].as_str().unwrap_or_default();
            let scope = Scope::normalize(folder.get("scope"));
            for item in scan_directory(Path::new(path)) {
                let id = format!(
                    "linked:{}:{}",
                    folder["id"].as_str().unwrap_or_default(),
                    item.name
                );
                let override_ = overrides.get(&id);
                skills.push(LinkedSkill {
                    enabled: override_
                        .and_then(|item| item.get("enabled"))
                        .and_then(Value::as_bool)
                        .unwrap_or(true),
                    bot_off: strings_of(override_.and_then(|item| item.get("botOff"))),
                    id,
                    name: item.name,
                    description: item.description,
                    source: folder["label"].as_str().unwrap_or_default().to_owned(),
                    scope: scope.clone(),
                    warnings: item.warnings,
                    disk_path: item.folder,
                    imported_at: item.imported_at,
                });
            }
        }
        skills
    }

    /// `workspaceSkillListingsForBot`: every workspace skill in the bot's scope that none of `shadowed` names.
    pub fn listings(&self, bot: &ScopeBot, shadowed: &[String]) -> Vec<Value> {
        let mut seen: Vec<String> = shadowed.to_vec();
        let mut out = Vec::new();
        let index = self.index();
        let mut names: Vec<&String> = index.keys().collect();
        names.sort();
        for name in names {
            if seen.contains(name) {
                continue;
            }
            let entry = &index[name];
            let scope = Scope::normalize(entry.get("scope"));
            if !scope.includes(bot) {
                continue;
            }
            seen.push(name.clone());
            let bot_off = strings_of(entry.get("botOff"));
            let enabled = entry["enabled"] == true && !bot_off.iter().any(|id| id == bot.id);
            let source = entry["source"].as_str().unwrap_or_default();
            let section = bot.section.map(crate::js_data::trim).unwrap_or_default();
            let source = if !scope.all_bots && scope.departments.iter().any(|one| one == section) {
                format!("{} · {source}", bot.section.unwrap_or_default())
            } else {
                source.to_owned()
            };
            let mut skill = Map::new();
            skill.insert("name".into(), json!(name));
            skill.insert("description".into(), entry["description"].clone());
            skill.insert("enabled".into(), json!(enabled));
            skill.insert("editable".into(), json!(false));
            skill.insert("source".into(), json!(source));
            skill.insert("sha256".into(), entry["sha256"].clone());
            skill.insert("importedAt".into(), entry["importedAt"].clone());
            skill.insert("warnings".into(), entry["warnings"].clone());
            skill.insert("skippedFiles".into(), json!([]));
            skill.insert("origin".into(), json!("all-bots"));
            if scope.all_bots {
                skill.insert("allBots".into(), json!(true));
            }
            skill.insert("workspaceId".into(), json!(format!("ws:{name}")));
            if model_off(&self.skill_dir(name).join("SKILL.md")) {
                skill.insert("disableModelInvocation".into(), json!(true));
            }
            out.push(Value::Object(skill));
        }
        for linked in self.linked() {
            if seen.contains(&linked.name) || !linked.scope.includes(bot) {
                continue;
            }
            seen.push(linked.name.clone());
            let mut skill = Map::new();
            skill.insert("name".into(), json!(linked.name));
            skill.insert("description".into(), json!(linked.description));
            skill.insert(
                "enabled".into(),
                json!(linked.enabled && !linked.bot_off.iter().any(|id| id == bot.id)),
            );
            skill.insert("editable".into(), json!(false));
            skill.insert("source".into(), json!(linked.source));
            skill.insert("sha256".into(), json!(""));
            skill.insert("importedAt".into(), json!(linked.imported_at));
            skill.insert("warnings".into(), json!(linked.warnings));
            skill.insert("skippedFiles".into(), json!([]));
            skill.insert("origin".into(), json!("all-bots"));
            if linked.scope.all_bots {
                skill.insert("allBots".into(), json!(true));
            }
            skill.insert("workspaceId".into(), json!(linked.id));
            if !linked.disk_path.is_empty()
                && model_off(&Path::new(&linked.disk_path).join("SKILL.md"))
            {
                skill.insert("disableModelInvocation".into(), json!(true));
            }
            out.push(Value::Object(skill));
        }
        out
    }

    /// `workspaceSkillsForBot`: the ones a turn uses, as `(name, SKILL.md)`.
    fn in_use(&self, bot: &ScopeBot) -> Vec<(String, PathBuf)> {
        let mut seen: Vec<String> = Vec::new();
        let mut out = Vec::new();
        let index = self.index();
        let mut names: Vec<&String> = index.keys().collect();
        names.sort();
        for name in names {
            let entry = &index[name];
            let off = strings_of(entry.get("botOff"))
                .iter()
                .any(|id| id == bot.id);
            if entry["enabled"] != true
                || off
                || !Scope::normalize(entry.get("scope")).includes(bot)
            {
                continue;
            }
            let file = self.skill_dir(name).join("SKILL.md");
            if !file.exists() {
                continue;
            }
            seen.push(name.clone());
            out.push((name.clone(), file));
        }
        for linked in self.linked() {
            if seen.contains(&linked.name) || !linked.enabled || linked.disk_path.is_empty() {
                continue;
            }
            if linked.bot_off.iter().any(|id| id == bot.id) || !linked.scope.includes(bot) {
                continue;
            }
            seen.push(linked.name.clone());
            out.push((linked.name, Path::new(&linked.disk_path).join("SKILL.md")));
        }
        out
    }

    /// `readWorkspaceSkillForBot`.
    pub fn read_for_bot(&self, bot: &ScopeBot, name: &str) -> Option<String> {
        if let Some((_, file)) = self
            .in_use(bot)
            .into_iter()
            .find(|(skill, _)| skill == name)
        {
            return read_text_no_follow(&file, Some(SKILL_FILE_MAX_BYTES));
        }
        let index = self.index();
        let entry = index.get(name)?;
        Scope::normalize(entry.get("scope"))
            .includes(bot)
            .then(|| {
                read_text_no_follow(
                    &self.skill_dir(name).join("SKILL.md"),
                    Some(SKILL_FILE_MAX_BYTES),
                )
            })
            .flatten()
    }

    /// `toggleWorkspaceSkillForBot`.
    pub fn toggle_for_bot(&self, bot: &ScopeBot, name: &str, enabled: bool) -> Option<Value> {
        let mut index = self.index();
        if let Some(entry) = index.get_mut(name) {
            let mut off = strings_of(entry.get("botOff"));
            off.retain(|id| id != bot.id);
            if !enabled {
                off.push(bot.id.to_owned());
            }
            off.sort_by_cached_key(|id| id.encode_utf16().collect::<Vec<_>>());
            off.dedup();
            entry["botOff"] = json!(off);
            write_json(&self.root().join("index.json"), &Value::Object(index)).ok()?;
            return self
                .listings(bot, &[])
                .into_iter()
                .find(|skill| skill["name"] == name);
        }
        let found = self.linked().into_iter().find(|skill| skill.name == name)?;
        let mut overrides = self.linked_overrides();
        let mut current = overrides
            .get(&found.id)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut off = strings_of(current.get("botOff"));
        off.retain(|id| id != bot.id);
        if !enabled {
            off.push(bot.id.to_owned());
        }
        off.sort_by_cached_key(|id| id.encode_utf16().collect::<Vec<_>>());
        off.dedup();
        let mut next = Map::new();
        if let Some(on) = current.shift_remove("enabled") {
            next.insert("enabled".into(), on);
        }
        next.insert("botOff".into(), json!(off));
        overrides.insert(found.id.clone(), Value::Object(next));
        write_json(
            &self.root().join("linked-overrides.json"),
            &Value::Object(overrides),
        )
        .ok()?;
        self.listings(bot, &[])
            .into_iter()
            .find(|skill| skill["name"] == name)
    }
}

struct Scanned {
    name: String,
    description: String,
    folder: String,
    warnings: Vec<String>,
    imported_at: String,
}

fn iso(meta: &fs::Metadata) -> String {
    let ms = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |elapsed| elapsed.as_millis() as i64);
    jiff::Timestamp::from_millisecond(ms).map_or_else(
        |_| String::new(),
        |at| {
            format!(
                "{}.{:03}Z",
                at.strftime("%Y-%m-%dT%H:%M:%S"),
                ms.rem_euclid(1000)
            )
        },
    )
}

/// `slugifySkillName`.
pub fn slugify(raw: &str) -> String {
    static EXTENSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\.(?:md|markdown|txt|skill|zip|mjs|js|cjs|ts|mts|cts|py|sh|bash|zsh|fish|ps1|rb|pl|php|lua|yaml|yml|json)\z")
            .expect("extension")
    });
    static OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^a-z0-9]+").expect("non slug"));
    let stripped = EXTENSION.replace(raw, "");
    let lower = crate::js_data::trim(&stripped).to_lowercase();
    let dashed = OTHER.replace_all(&lower, "-");
    let cleaned = crate::data::js_slice(dashed.trim_matches('-'), 64);
    if is_skill_name(&cleaned) {
        cleaned
    } else {
        "new-skill".into()
    }
}

fn script_description(content: &str, filename: &str) -> String {
    static LEADS: LazyLock<[Regex; 4]> = LazyLock::new(|| {
        [r"\A//+\s*", r"\A/\*\*?\s*", r"\A\*+\s*", r"\A#+\s*"]
            .map(|pattern| Regex::new(pattern).expect("comment lead"))
    });
    for raw in content.split('\n').take(20) {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let line = crate::js_data::trim(raw);
        if line.is_empty() || line.starts_with("#!") || ["/**", "/*", "*/"].contains(&line) {
            continue;
        }
        let mut comment = line.to_owned();
        for lead in LEADS.iter() {
            comment = lead.replace(&comment, "").into_owned();
        }
        if let Some(stripped) = comment.strip_suffix("*/") {
            comment = stripped.to_owned();
        }
        let comment = crate::js_data::trim(&comment).to_owned();
        if comment != line && crate::data::js_len(&comment) >= 6 && !comment.starts_with('@') {
            return crate::data::js_slice(&comment, 220);
        }
        if !line.starts_with("//") && !line.starts_with('*') && !line.starts_with('#') {
            break;
        }
    }
    format!("Run the {filename} script.")
}

fn script_file(name: &str) -> bool {
    static SCRIPT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\.(?:mjs|js|cjs|ts|mts|cts|py|sh|bash|zsh|fish|ps1|rb|pl|php|lua)\z")
            .expect("script file")
    });
    SCRIPT.is_match(name)
}

/// `scanSkillDirectory(root, { nested: true, maxDepth: 2, allowBareScripts: true })`.
fn scan_directory(root: &Path) -> Vec<Scanned> {
    if !fs::metadata(root).is_ok_and(|meta| meta.is_dir()) {
        return Vec::new();
    }
    let mut found: Vec<Scanned> = Vec::new();
    let inspect = |folder: &Path, fallback: &str, found: &mut Vec<Scanned>| -> bool {
        let file = folder.join("SKILL.md");
        let Some(text) = read_text_no_follow(&file, Some(SKILL_FILE_MAX_BYTES)) else {
            return false;
        };
        let fm = read_frontmatter(&text);
        let raw_name = fm
            .as_ref()
            .and_then(|fm| fm.fields.get("name"))
            .map(|name| crate::js_data::trim(name).to_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| fallback.to_owned());
        let name = slugify(&raw_name);
        if !is_skill_name(&name) || found.iter().any(|skill| skill.name == name) {
            return true;
        }
        let description = described(&text, fm.as_ref());
        let imported_at = fs::metadata(&file)
            .map(|meta| iso(&meta))
            .unwrap_or_default();
        found.push(Scanned {
            name,
            description,
            folder: folder.to_string_lossy().into_owned(),
            warnings: scan_skill_text(&text)
                .into_iter()
                .map(str::to_owned)
                .collect(),
            imported_at,
        });
        true
    };
    let base = root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if inspect(root, &base, &mut found) {
        return found;
    }
    fn walk(
        dir: &Path,
        depth: usize,
        found: &mut Vec<Scanned>,
        inspect: &dyn Fn(&Path, &str, &mut Vec<Scanned>) -> bool,
    ) {
        if depth > 2 || found.len() >= 250 {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut names: Vec<String> = entries
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort_by_cached_key(|name| name.encode_utf16().collect::<Vec<_>>());
        for entry in names {
            if entry.starts_with('.') || entry == "node_modules" || entry == "__pycache__" {
                continue;
            }
            let full = dir.join(&entry);
            let Ok(meta) = fs::metadata(&full) else {
                continue;
            };
            if meta.is_dir() {
                if !inspect(&full, &entry, found) && depth < 2 {
                    walk(&full, depth + 1, found, inspect);
                }
            } else if depth == 1 && meta.is_file() && script_file(&entry) {
                let Some(text) = read_text_no_follow(&full, Some(SKILL_FILE_MAX_BYTES)) else {
                    continue;
                };
                let name = slugify(&entry);
                if !is_skill_name(&name) || found.iter().any(|skill| skill.name == name) {
                    continue;
                }
                found.push(Scanned {
                    name,
                    description: script_description(&text, &entry),
                    folder: dir.to_string_lossy().into_owned(),
                    warnings: scan_skill_text(&text)
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                    imported_at: iso(&meta),
                });
            }
        }
    }
    walk(root, 1, &mut found, &inspect);
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}
