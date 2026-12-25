#[cfg(unix)]
pub(super) mod export;
pub(crate) mod frontmatter;
#[cfg(unix)]
pub(crate) mod install;
mod legacy;
pub(crate) mod skill_files;
#[cfg(unix)]
pub(super) use install::InstallTemplate;

use crate::community_catalog::valid_picture;
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet},
};
use std::{fmt, sync::LazyLock};

pub(super) const BODY_LIMIT: usize = 10 * 1024 * 1024;
const FOLDER_LIMIT: usize = 5 * 1024 * 1024;
const MAX_FILES: usize = 300;
pub(super) const MANIFEST_LIMIT: usize = 4 * 1024 * 1024;

pub(super) const NO_MANIFEST: &str = "This folder has no bot.md or team.md.";
pub(super) const NEWER_PACKAGE: &str =
    "This file was made by a newer OpenMausBot. Update the app, then import it again.";
pub(super) const INVALID_BODY: &str = "invalid JSON body";
pub(super) const UNSUPPORTED_VERSION: &str = "Package version is not supported";

#[derive(Debug)]
pub(super) enum PreviewError {
    Invalid,
    Refused(Cow<'static, str>),
    TooLarge,
    #[cfg(unix)]
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ManifestKind {
    Bot,
    Team,
    LegacyMarkdown,
    LegacyJson,
}

pub(super) fn manifest_kind(path: &str) -> Option<ManifestKind> {
    Some(match path {
        "bot.md" => ManifestKind::Bot,
        "team.md" => ManifestKind::Team,
        "botmrr.md" => ManifestKind::LegacyMarkdown,
        "team.mausteam.json" => ManifestKind::LegacyJson,
        path if path.strip_suffix(".openmaus.json").is_some_and(|stem| {
            !stem.is_empty()
                && stem
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || b"_.-".contains(&ch))
        }) =>
        {
            ManifestKind::LegacyJson
        }
        _ => return None,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Upload {
    #[serde(deserialize_with = "upload_files")]
    files: BTreeMap<String, String>,
}

fn upload_files<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, String>, D::Error> {
    struct Files;
    impl<'de> Visitor<'de> for Files {
        type Value = BTreeMap<String, String>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a map of uploaded template files")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut files = BTreeMap::new();
            while let Some(key) = map.next_key()? {
                if files.len() == MAX_FILES * 4 {
                    return Err(de::Error::custom("too many uploaded template files"));
                }
                if files.insert(key, map.next_value()?).is_some() {
                    return Err(de::Error::custom("duplicate uploaded template file"));
                }
            }
            Ok(files)
        }
    }
    deserializer.deserialize_map(Files)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    name: String,
    tagline: String,
    summary: String,
    requirements: Requirements,
    team: Option<Team>,
    #[serde(default)]
    agents: Vec<Agent>,
    #[serde(default)]
    skills: Vec<String>,
    #[serde(default)]
    skill_files: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    routines: Vec<Routine>,
    #[serde(default)]
    connections: Vec<App>,
    #[serde(default)]
    rooms: Vec<Room>,
}

#[derive(Deserialize)]
struct Requirements {
    #[serde(default)]
    apps: Vec<App>,
    capabilities: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Team {
    leader: Option<String>,
    brief: Option<String>,
}

#[derive(Deserialize)]
struct Agent {
    key: String,
    name: String,
    title: Option<String>,
    description: Option<String>,
    soul: Option<String>,
    appearance: Appearance,
    #[serde(default)]
    skills: Vec<String>,
    seed: Option<skill_files::Seed>,
}

#[derive(Deserialize)]
struct Appearance {
    color: String,
    avatar: Option<String>,
}

#[derive(Deserialize)]
struct Routine {
    name: String,
    agent: String,
    prompt: String,
}

#[derive(Deserialize)]
struct App {
    label: String,
    reason: String,
}

#[derive(Deserialize)]
struct Room {
    name: String,
    members: Vec<String>,
}

pub(super) fn preview(body: &[u8]) -> Result<Value, PreviewError> {
    let upload: Upload = omb_backend::json_input::from_slice(body)
        .map_err(|_| PreviewError::Refused(INVALID_BODY.into()))?;
    let (kind, manifest, files) = folder(&upload)?;
    preview_manifest(kind, manifest, |path, _| {
        files
            .get(path)
            .copied()
            .map(Cow::Borrowed)
            .ok_or(PreviewError::Invalid)
    })
}

pub(super) fn preview_manifest<'a>(
    kind: ManifestKind,
    content: &str,
    read: impl FnMut(&str, usize) -> Result<Cow<'a, str>, PreviewError>,
) -> Result<Value, PreviewError> {
    let scope = if kind == ManifestKind::Bot {
        "bot"
    } else {
        "department"
    };
    if kind == ManifestKind::LegacyJson {
        return legacy::preview_json(content);
    }
    if kind == ManifestKind::LegacyMarkdown && content.len() > legacy::MARKDOWN_LIMIT {
        return Err(PreviewError::TooLarge);
    }
    let metadata = if kind == ManifestKind::LegacyMarkdown {
        frontmatter::read_legacy(content)?
    } else {
        frontmatter::read(content)?
    };
    let version = metadata.get("botmrr").and_then(Value::as_f64);
    if kind == ManifestKind::LegacyMarkdown || version == Some(1.0) {
        return legacy::preview_markdown(scope, content, metadata);
    }
    if version != Some(2.0) {
        return Err(PreviewError::Invalid);
    }
    let manifest: Manifest =
        serde_json::from_value(Value::Object(metadata)).map_err(|_| PreviewError::Invalid)?;
    let mut assets = Assets {
        read,
        used: HashMap::new(),
        bytes: content.len(),
        expanded_pictures: 0,
    };
    manifest.details(scope, &mut assets)
}

/// A version 2 or 3 package document's details, read as the template folder `writeShareFolder` would make of it.
#[cfg(unix)]
fn preview_package(package: Map<String, Value>) -> Result<Value, PreviewError> {
    let install::UpgradedV1 {
        metadata, files, ..
    } = install::package_as_folder(package)?;
    let manifest: Manifest =
        serde_json::from_value(Value::Object(metadata)).map_err(|_| PreviewError::Invalid)?;
    let mut assets = Assets {
        read: |path: &str, _: usize| {
            files
                .get(path)
                .map(|content| Cow::Owned(content.clone()))
                .ok_or(PreviewError::Invalid)
        },
        used: HashMap::new(),
        bytes: 0,
        expanded_pictures: 0,
    };
    manifest.details("department", &mut assets)
}

type Folder<'a> = (ManifestKind, &'a str, BTreeMap<&'a str, &'a str>);

fn folder(upload: &Upload) -> Result<Folder<'_>, PreviewError> {
    let safe: Vec<_> = upload
        .files
        .iter()
        .filter_map(|(path, data)| safe_path(path).map(|path| (path, data.as_str())))
        .collect();
    let rooted = |path: &str| manifest_kind(path).is_some();
    let prefix = if safe.iter().any(|(path, _)| rooted(path)) {
        ""
    } else {
        let (leading, _) = safe
            .first()
            .and_then(|(path, _)| path.split_once('/'))
            .ok_or(PreviewError::Refused(NO_MANIFEST.into()))?;
        let prefix = &safe[0].0[..leading.len() + 1];
        if safe.iter().any(|(path, _)| !path.starts_with(prefix)) {
            return Err(PreviewError::Invalid);
        }
        prefix
    };
    let mut files = BTreeMap::new();
    for (path, data) in safe {
        if files.insert(&path[prefix.len()..], data).is_some() {
            return Err(PreviewError::Invalid);
        }
    }
    let (kind, content) = match (files.get("bot.md"), files.get("team.md")) {
        (Some(manifest), None) => (ManifestKind::Bot, *manifest),
        (None, Some(manifest)) => (ManifestKind::Team, *manifest),
        (Some(_), Some(_)) => {
            return Err(PreviewError::Refused(
                "A template folder holds bot.md or team.md, not both.".into(),
            ));
        }
        (None, None) => {
            if let Some(markdown) = files.get("botmrr.md") {
                (ManifestKind::LegacyMarkdown, *markdown)
            } else {
                let (path, json) = files
                    .iter()
                    .find(|(path, _)| manifest_kind(path) == Some(ManifestKind::LegacyJson))
                    .ok_or(PreviewError::Refused(NO_MANIFEST.into()))?;
                if serde_json::from_str::<serde::de::IgnoredAny>(json).is_err() {
                    return Err(PreviewError::Refused(
                        format!("{path} is not valid JSON.").into(),
                    ));
                }
                (ManifestKind::LegacyJson, *json)
            }
        }
    };
    if content.len() > MANIFEST_LIMIT {
        return Err(PreviewError::TooLarge);
    }
    Ok((kind, content, files))
}

struct Assets<R> {
    read: R,
    used: HashMap<String, usize>,
    bytes: usize,
    expanded_pictures: usize,
}

impl<'a, R: FnMut(&str, usize) -> Result<Cow<'a, str>, PreviewError>> Assets<R> {
    fn read(&mut self, path: &str) -> Result<Cow<'a, str>, PreviewError> {
        let previous = self.used.get(path).copied();
        let limit = previous.unwrap_or(FOLDER_LIMIT - self.bytes);
        if previous.is_none() && self.used.len() + 1 >= MAX_FILES {
            return Err(PreviewError::TooLarge);
        }
        let value = (self.read)(path, limit)?;
        if value.len() > limit {
            return Err(PreviewError::TooLarge);
        }
        if previous.is_none() {
            self.used.insert(path.to_owned(), value.len());
            self.bytes += value.len();
        }
        Ok(value)
    }
}

impl Manifest {
    fn details<'a>(
        self,
        scope: &str,
        assets: &mut Assets<impl FnMut(&str, usize) -> Result<Cow<'a, str>, PreviewError>>,
    ) -> Result<Value, PreviewError> {
        if self.agents.len() > 200
            || self.rooms.len() > 30
            || self.routines.len() > 50
            || self.connections.len() > 20
            || self.requirements.apps.len() > 30
            || self.agents.is_empty() == self.team.is_some()
            || self.agents.is_empty() && (!self.routines.is_empty() || !self.rooms.is_empty())
        {
            return Err(PreviewError::Invalid);
        }
        let mut bots = Vec::with_capacity(self.agents.len());
        let mut names = HashMap::new();
        let mut referenced = HashSet::new();
        let leader = self.team.as_ref().and_then(|team| team.leader.as_deref());
        for agent in &self.agents {
            let id = text(&agent.key, 64)?;
            let name = text(&agent.name, 100)?;
            if !key(id, true) || names.insert(id, name).is_some() || agent.skills.len() > 30 {
                return Err(PreviewError::Invalid);
            }
            let mut bot_skills = HashSet::new();
            for skill in &agent.skills {
                if !bot_skills.insert(skill.as_str()) {
                    return Err(PreviewError::Invalid);
                }
                referenced.insert(skill.as_str());
            }
            bots.push(agent.details(id, name, leader, assets)?);
        }
        if leader.is_some_and(|key| !names.contains_key(key)) {
            return Err(PreviewError::Invalid);
        }
        let mut skills = Vec::new();
        let mut seen = HashSet::new();
        for skill in self
            .skills
            .iter()
            .chain(self.agents.iter().flat_map(|agent| &agent.skills))
        {
            if seen.insert(skill.as_str()) {
                if seen.len() > 120 {
                    return Err(PreviewError::TooLarge);
                }
                let description = load_skill(skill, self.skill_files.get(skill), assets)?;
                if referenced.contains(skill.as_str()) || self.agents.is_empty() {
                    skills.push(json!({ "name": skill, "description": description }));
                }
            }
        }
        let name_for = |id: &str| names.get(id).copied().ok_or(PreviewError::Invalid);
        let routines = self.routines.iter().map(|routine| Ok(json!({
            "name": text(&routine.name, 80)?, "bot": name_for(&routine.agent)?, "prompt": text(&routine.prompt, 20_000)?,
        }))).collect::<Result<Vec<_>, PreviewError>>()?;
        let rooms = self
            .rooms
            .iter()
            .map(|room| {
                let members = room
                    .members
                    .iter()
                    .map(|id| name_for(id))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(json!({ "name": text(&room.name, 100)?, "members": members }))
            })
            .collect::<Result<Vec<_>, PreviewError>>()?;
        let apps = self
            .requirements
            .apps
            .iter()
            .chain(&self.connections)
            .map(|app| {
                Ok(json!({ "label": text(&app.label, 100)?, "reason": text(&app.reason, 240)? }))
            })
            .collect::<Result<Vec<_>, PreviewError>>()?;
        let mut details = json!({
            "scope": scope, "name": text(&self.name, 100)?, "tagline": text(&self.tagline, 160)?,
            "summary": text(&self.summary, 2_000)?,
        });
        details["bots"] = Value::Array(bots);
        details["skills"] = Value::Array(skills);
        details["routines"] = Value::Array(routines);
        details["apps"] = Value::Array(apps);
        details["groupChats"] = Value::Array(rooms);
        if let Some(brief) = self.team.as_ref().and_then(|team| team.brief.as_ref()) {
            if brief.len() > 24_000 {
                return Err(PreviewError::TooLarge);
            }
            if !brief.trim().is_empty() {
                details["brief"] = json!(brief);
            }
        }
        Ok(Value::Object(Map::from_iter([("details".into(), details)])))
    }
}

impl Agent {
    fn details<'a>(
        &self,
        id: &str,
        name: &str,
        leader: Option<&str>,
        assets: &mut Assets<impl FnMut(&str, usize) -> Result<Cow<'a, str>, PreviewError>>,
    ) -> Result<Value, PreviewError> {
        if !matches!(
            self.appearance.color.as_str(),
            "green"
                | "blue"
                | "red"
                | "orange"
                | "purple"
                | "cyan"
                | "pink"
                | "yellow"
                | "teal"
                | "coral"
                | "silver"
                | "chrome"
        ) || name.contains(['\r', '\n'])
        {
            return Err(PreviewError::Invalid);
        }
        if let Some(seed) = &self.seed {
            seed.check()?;
        }
        let mut bot = json!({ "key": id, "name": name, "color": self.appearance.color, "skills": self.skills });
        copy_text(&mut bot, "title", self.title.as_deref(), 200)?;
        copy_text(&mut bot, "description", self.description.as_deref(), 4_000)?;
        if let Some(soul) = self.soul.as_ref().filter(|soul| !soul.is_empty()) {
            if soul.len() > 24_000 {
                return Err(PreviewError::TooLarge);
            }
            bot["instructions"] = json!(soul);
        }
        if let Some(avatar) = &self.appearance.avatar {
            let (_, extension) = avatar
                .strip_prefix("avatars/")
                .and_then(|path| path.rsplit_once('.'))
                .filter(|(name, _)| name.len() <= 64 && key(name, true))
                .ok_or(PreviewError::Invalid)?;
            let mime = match extension {
                "png" => "png",
                "webp" => "webp",
                "jpg" | "jpeg" => "jpeg",
                _ => return Err(PreviewError::Invalid),
            };
            let picture = assets.read(avatar)?;
            assets.expanded_pictures += picture.len();
            if assets.expanded_pictures > MANIFEST_LIMIT {
                return Err(PreviewError::TooLarge);
            }
            if !picture.starts_with(&format!("data:image/{mime};base64,"))
                || !valid_picture(&picture)
            {
                return Err(PreviewError::Invalid);
            }
            bot["picture"] = json!(picture);
        }
        if leader == Some(id) {
            bot["lead"] = json!(true);
        }
        Ok(bot)
    }
}

fn load_skill<'a>(
    skill: &str,
    listed: Option<&Vec<String>>,
    assets: &mut Assets<impl FnMut(&str, usize) -> Result<Cow<'a, str>, PreviewError>>,
) -> Result<String, PreviewError> {
    if skill.is_empty()
        || skill.len() > 64
        || !skill.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
    {
        return Err(PreviewError::Invalid);
    }
    let content = assets.read(&format!("skills/{skill}/SKILL.md"))?;
    if content.len() > 256 * 1024 {
        return Err(PreviewError::TooLarge);
    }
    let mut name = None;
    let mut description = None;
    for line in frontmatter::block(&content)?.lines() {
        let Some((field, value)) = line.split_once(':') else {
            continue;
        };
        if field.eq_ignore_ascii_case("name") {
            name = Some(unquote_skill_field(value.trim()));
        } else if field.eq_ignore_ascii_case("description") {
            description = Some(unquote_skill_field(value.trim()));
        }
    }
    if name.as_deref() != Some(skill) {
        return Err(PreviewError::Invalid);
    }
    if let Some(listed) = listed {
        skill_files::read_listed(skill, listed, |path, _| assets.read(path))?;
    }
    description
        .filter(|value| !value.trim().is_empty() && value.encode_utf16().count() <= 1_024)
        .map(|value| value.trim().to_owned())
        .ok_or(PreviewError::Invalid)
}

fn unquote_skill_field(value: &str) -> String {
    if let Some(value) = value.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return value.replace("''", "'");
    }
    let Some(value) = value.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return value.to_owned();
    };
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.peek() {
                Some('"' | '\\') => out.push(chars.next().unwrap()),
                Some('n') => {
                    chars.next();
                    out.push('\n');
                }
                _ => out.push(c),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn safe_path(path: &str) -> Option<&str> {
    let path = path.strip_prefix("./").unwrap_or(path);
    (!path.is_empty()
        && path.encode_utf16().count() <= 300
        && !path.contains(|c: char| c.is_control() || "\\<>:\"|?*".contains(c))
        && path
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(['.', ' '])))
    .then_some(path)
}

fn skill_sidecar_path(path: &str) -> bool {
    static DEVICE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^(?:con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³])(?:\..*)?$").unwrap()
    });
    static SECRET: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
        r"^(?:.+\.(?:env|pem|key|p12|pfx|keystore|jks|kdbx|ppk|gpg|asc|crt|cer|der)|env(?:\..*)?|id_(?:rsa|dsa|ecdsa|ed25519)(?:\.pub)?|credentials?(?:\..*)?|secrets?(?:\..*)?|.+[-_.]secrets?\.[a-z]+|tokens?\.(?:json|txt|ya?ml)|auth\.json|service[-_]?account.*\.json|netrc|npmrc|pypirc)$"
    ).unwrap()
    });
    let path = path.to_ascii_lowercase();
    path.split('/').all(|part| {
        part.len() <= 120
            && !matches!(part, "skill.md" | "node_modules" | "__pycache__" | "venv")
            && !DEVICE.is_match(part)
    }) && !SECRET.is_match(path.rsplit('/').next().unwrap_or_default())
}

fn key(key: &str, underscore: bool) -> bool {
    let alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let mut bytes = key.bytes();
    bytes.next().is_some_and(alnum)
        && bytes.all(|b| alnum(b) || b == b'-' || underscore && b == b'_')
}

fn text(value: &str, limit: usize) -> Result<&str, PreviewError> {
    let value = value.trim();
    if value.is_empty() || value.encode_utf16().count() > limit {
        return Err(PreviewError::Invalid);
    }
    Ok(value)
}

fn copy_text(
    wire: &mut Value,
    field: &str,
    value: Option<&str>,
    limit: usize,
) -> Result<(), PreviewError> {
    if let Some(value) = value.filter(|value| !value.trim().is_empty()) {
        wire[field] = json!(text(value, limit)?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn upload(files: &[(&str, &str)]) -> Vec<u8> {
        let map: BTreeMap<&str, &str> = files.iter().copied().collect();
        serde_json::to_vec(&json!({ "files": map })).unwrap()
    }

    fn bot_md() -> String {
        let manifest = json!({
            "botmrr": 2.0, "name": "H", "tagline": "T", "summary": "S",
            "requirements": {}, "team": {},
            "agents": [{ "key": "helper", "name": "Helper", "appearance": { "color": "blue" } }],
        });
        format!("---\n{manifest}\n---\n\n# H\n")
    }

    #[test]
    fn valid_bot_previews() {
        let details = preview(&upload(&[("bot.md", &bot_md())])).unwrap();
        assert_eq!(details["details"]["scope"], json!("bot"));
        assert_eq!(details["details"]["bots"][0]["key"], json!("helper"));
    }

    #[test]
    fn malformed_uploads_fail_without_panicking() {
        for body in [
            Vec::new(),
            b"[1,2]".to_vec(),
            b"{}".to_vec(),
            b"{\"files\": []}".to_vec(),
            b"{\"files\": {}}".to_vec(),
            upload(&[("bot.md", "---\n{}")]),
            upload(&[("../bot.md", &bot_md())]),
            upload(&[("./../bot.md", &bot_md())]),
            upload(&[("bot.md", &bot_md()), ("team.md", &bot_md())]),
            upload(&[("bot.md", &bot_md().replace("2.0", "3.0"))]),
            b"{\"files\": {\"bot.md\": \"a\", \"bot.md\": \"b\"}}".to_vec(),
        ] {
            assert!(preview(&body).is_err(), "accepted {body:?}");
        }
    }

    #[test]
    fn deep_frontmatter_hits_the_node_budget() {
        let mut manifest = String::from("k: 1");
        for _ in 0..40 {
            manifest = format!("k:\n  {}", manifest.replace('\n', "\n  "));
        }
        let body = upload(&[("bot.md", &format!("---\n{manifest}\n---\n"))]);
        assert!(matches!(preview(&body), Err(PreviewError::TooLarge)));
    }

    #[test]
    fn oversized_asset_fails() {
        let big = "x".repeat(FOLDER_LIMIT + 1);
        assert!(matches!(
            preview(&upload(&[("bot.md", &big)])),
            Err(PreviewError::TooLarge)
        ));
    }

    #[test]
    fn upload_key_flood_fails() {
        let mut files = BTreeMap::new();
        for i in 0..=MAX_FILES * 4 {
            files.insert(format!("f{i}.md"), String::new());
        }
        let body = serde_json::to_vec(&json!({ "files": files })).unwrap();
        assert!(preview(&body).is_err());
    }

    #[test]
    fn safe_path_rejects_escapes() {
        assert_eq!(safe_path("bot.md"), Some("bot.md"));
        assert_eq!(safe_path("./bot.md"), Some("bot.md"));
        assert_eq!(safe_path("skills/x/SKILL.md"), Some("skills/x/SKILL.md"));
        for path in [
            "",
            "/bot.md",
            "../bot.md",
            "./../bot.md",
            "a/../../bot.md",
            "a//bot.md",
            "a/./bot.md",
            ".hidden/bot.md",
            "bot.md ",
            "trailing./bot.md",
            "back\\slash.md",
            "colon:name.md",
            "control\x07.md",
        ] {
            assert_eq!(safe_path(path), None, "accepted {path:?}");
        }
    }

    fn team_md(manifest: Value) -> String {
        format!("---\n{manifest}\n---\n\n# Team\n")
    }

    fn team_manifest() -> Value {
        json!({
            "botmrr": 2.0, "name": "Crew", "tagline": "T", "summary": "S",
            "requirements": { "apps": [{ "label": "Mail", "reason": "Reads mail" }] },
            "team": { "leader": "helper", "brief": "Help the crew." },
            "agents": [
                { "key": "helper", "name": "Helper", "title": "Lead", "appearance": { "color": "blue" }, "skills": ["deep-research"] },
                { "key": "scout", "name": "Scout", "appearance": { "color": "green" } },
            ],
            "skills": ["deep-research"],
            "skillFiles": { "deep-research": ["notes.md"] },
            "routines": [{ "name": "Daily", "agent": "helper", "prompt": "Summarize" }],
            "connections": [{ "label": "Chat", "reason": "Talks" }],
            "rooms": [{ "name": "War room", "members": ["helper", "scout"] }],
        })
    }

    const SKILL_MD: &str = "---\nname: deep-research\ndescription: Finds things\n---\n";

    #[test]
    fn team_preview_expands_skills_routines_rooms_and_apps() {
        let body = upload(&[
            ("team.md", &team_md(team_manifest())),
            ("skills/deep-research/SKILL.md", SKILL_MD),
            ("skills/deep-research/notes.md", "notes"),
        ]);
        let details = preview(&body).unwrap();
        let details = &details["details"];
        assert_eq!(details["scope"], json!("department"));
        assert_eq!(details["brief"], json!("Help the crew."));
        assert_eq!(details["bots"][0]["lead"], json!(true));
        assert_eq!(details["bots"][0]["title"], json!("Lead"));
        assert_eq!(
            details["skills"],
            json!([{ "name": "deep-research", "description": "Finds things" }])
        );
        assert_eq!(
            details["routines"],
            json!([{ "name": "Daily", "bot": "Helper", "prompt": "Summarize" }])
        );
        assert_eq!(
            details["groupChats"],
            json!([{ "name": "War room", "members": ["Helper", "Scout"] }])
        );
        assert_eq!(
            details["apps"],
            json!([
                { "label": "Mail", "reason": "Reads mail" },
                { "label": "Chat", "reason": "Talks" },
            ])
        );
    }

    #[test]
    fn team_preview_rejects_broken_references() {
        let mut unknown_leader = team_manifest();
        unknown_leader["team"] = json!({ "leader": "ghost" });
        let mut unknown_routine = team_manifest();
        unknown_routine["routines"] = json!([{ "name": "Daily", "agent": "ghost", "prompt": "x" }]);
        let mut dup_key = team_manifest();
        dup_key["agents"] = json!([
            { "key": "helper", "name": "A", "appearance": { "color": "blue" } },
            { "key": "helper", "name": "B", "appearance": { "color": "red" } },
        ]);
        let mut bad_color = team_manifest();
        bad_color["agents"][0]["appearance"] = json!({ "color": "mauve" });
        for manifest in [unknown_leader, unknown_routine, dup_key, bad_color] {
            let body = upload(&[
                ("team.md", &team_md(manifest.clone())),
                ("skills/deep-research/SKILL.md", SKILL_MD),
                ("skills/deep-research/notes.md", "notes"),
            ]);
            assert!(preview(&body).is_err(), "accepted {manifest}");
        }
        let mismatched = upload(&[
            ("team.md", &team_md(team_manifest())),
            (
                "skills/deep-research/SKILL.md",
                "---\nname: other\ndescription: Finds things\n---\n",
            ),
            ("skills/deep-research/notes.md", "notes"),
        ]);
        assert!(preview(&mismatched).is_err());
    }

    #[test]
    fn prefixed_folder_and_legacy_manifests_preview() {
        let body = upload(&[("pkg/bot.md", &bot_md())]);
        let details = preview(&body).unwrap();
        assert_eq!(details["details"]["scope"], json!("bot"));

        let kind = manifest_kind("bot.md");
        assert_eq!(kind, Some(ManifestKind::Bot));
        assert_eq!(
            manifest_kind("team.mausteam.json"),
            Some(ManifestKind::LegacyJson)
        );
        assert_eq!(
            manifest_kind("crew.openmaus.json"),
            Some(ManifestKind::LegacyJson)
        );
        assert_eq!(manifest_kind(".openmaus.json"), None);
        assert_eq!(manifest_kind("notes.md"), None);
    }

    #[test]
    fn skill_fields_unquote_like_yaml() {
        assert_eq!(unquote_skill_field("'it''s'"), "it's");
        assert_eq!(unquote_skill_field("\"a\\\"b\""), "a\"b");
        assert_eq!(unquote_skill_field("\"a\\\\b\""), "a\\b");
        assert_eq!(unquote_skill_field("\"a\\nb\""), "a\nb");
        assert_eq!(unquote_skill_field("\"a\\xb\""), "a\\xb");
        assert_eq!(unquote_skill_field("plain"), "plain");
        assert_eq!(unquote_skill_field("'unclosed"), "'unclosed");
    }

    #[test]
    fn bot_preview_carries_soul_avatar_and_rejects_bad_assets() {
        let png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFAAH/q842iQAAAABJRU5ErkJggg==";
        let mut manifest = json!({
            "botmrr": 2.0, "name": "H", "tagline": "T", "summary": "S",
            "requirements": {}, "team": {},
            "agents": [{ "key": "helper", "name": "Helper", "title": "Lead", "description": "Does things", "soul": "Be kind", "appearance": { "color": "blue", "avatar": "avatars/helper.png" } }],
        });
        let body = upload(&[
            ("bot.md", &team_md(manifest.clone())),
            ("avatars/helper.png", png),
        ]);
        let details = preview(&body).unwrap();
        let bot = &details["details"]["bots"][0];
        assert_eq!(bot["instructions"], json!("Be kind"));
        assert_eq!(bot["description"], json!("Does things"));
        assert_eq!(bot["picture"], json!(png));

        manifest["agents"][0]["appearance"] =
            json!({ "color": "blue", "avatar": "avatars/helper.gif" });
        let body = upload(&[
            ("bot.md", &team_md(manifest.clone())),
            ("avatars/helper.gif", png),
        ]);
        assert!(preview(&body).is_err());

        manifest["agents"][0]["appearance"] =
            json!({ "color": "blue", "avatar": "pics/helper.png" });
        let body = upload(&[
            ("bot.md", &team_md(manifest.clone())),
            ("pics/helper.png", png),
        ]);
        assert!(preview(&body).is_err());

        manifest["agents"][0]["appearance"] = json!({ "color": "blue" });
        manifest["agents"][0]["soul"] = json!("x".repeat(24_001));
        let body = upload(&[("bot.md", &team_md(manifest))]);
        assert!(matches!(preview(&body), Err(PreviewError::TooLarge)));
    }

    #[test]
    fn skill_sidecars_are_screened() {
        let mut bad_name = team_manifest();
        bad_name["skills"] = json!(["Bad_Name"]);
        let body = upload(&[("team.md", &team_md(bad_name))]);
        assert!(preview(&body).is_err());

        for sidecar in [
            "../evil.md",
            "token.json",
            ".env",
            "SKILL.md",
            "a/b/c/d/e/f/g.md",
        ] {
            let mut manifest = team_manifest();
            manifest["skillFiles"] = json!({ "deep-research": [sidecar] });
            let body = upload(&[
                ("team.md", &team_md(manifest)),
                ("skills/deep-research/SKILL.md", SKILL_MD),
            ]);
            assert!(preview(&body).is_err(), "accepted sidecar {sidecar}");
        }

        let mut manifest = team_manifest();
        manifest["skillFiles"] = json!({ "deep-research": ["Notes.md", "notes.md"] });
        let body = upload(&[
            ("team.md", &team_md(manifest)),
            ("skills/deep-research/SKILL.md", SKILL_MD),
            ("skills/deep-research/Notes.md", "a"),
            ("skills/deep-research/notes.md", "b"),
        ]);
        assert!(preview(&body).is_err());

        let mut manifest = team_manifest();
        manifest["skillFiles"] = json!({ "deep-research": ["notes.md"] });
        let body = upload(&[
            ("team.md", &team_md(manifest)),
            ("skills/deep-research/SKILL.md", SKILL_MD),
            ("skills/deep-research/notes.md", "bad\0byte"),
        ]);
        assert!(preview(&body).is_err());

        let quoted = upload(&[
            ("team.md", &team_md(team_manifest())),
            (
                "skills/deep-research/SKILL.md",
                "---\nname: deep-research\ndescription: 'Finds ''things'''\n---\n",
            ),
            ("skills/deep-research/notes.md", "notes"),
        ]);
        let details = preview(&quoted).unwrap();
        assert_eq!(
            details["details"]["skills"][0]["description"],
            json!("Finds 'things'")
        );
    }

    #[test]
    fn oversized_brief_and_skill_fail() {
        let mut manifest = team_manifest();
        manifest["team"] = json!({ "leader": "helper", "brief": "x".repeat(24_001) });
        let body = upload(&[
            ("team.md", &team_md(manifest)),
            ("skills/deep-research/SKILL.md", SKILL_MD),
            ("skills/deep-research/notes.md", "notes"),
        ]);
        assert!(matches!(preview(&body), Err(PreviewError::TooLarge)));

        let big_skill = format!(
            "---\nname: deep-research\ndescription: {}\n---\n{}",
            "ok",
            "x".repeat(256 * 1024)
        );
        let body = upload(&[
            ("team.md", &team_md(team_manifest())),
            ("skills/deep-research/SKILL.md", &big_skill),
            ("skills/deep-research/notes.md", "notes"),
        ]);
        assert!(matches!(preview(&body), Err(PreviewError::TooLarge)));
    }

    const LEGACY_HEADINGS: &str = "## Activation\n## Mission\n## Outcomes\n## Connections\n## Team\n## Chief of Staff\n## Completion rule\n";

    fn legacy_markdown() -> String {
        format!(
            "---\nbotmrr: 1\nid: old-bot\nname: Old\ntagline: T\nsummary: S\nrelease: 1.2.3\ncategory: Ops\nauthor:\n  name: Ada\nlicense: MIT\noutcomes: [Ships]\nsetupMinutes: 10\nrequirements:\n  capabilities: [email]\nagents:\n  - key: helper\n    name: Helper\n    appearance:\n      color: blue\n---\n{LEGACY_HEADINGS}"
        )
    }

    fn legacy_package() -> Value {
        json!({
            "name": "Old", "tagline": "T", "summary": "S",
            "requirements": { "capabilities": ["email"] },
            "agents": [{ "key": "helper", "name": "Helper", "appearance": { "color": "blue" }, "skills": ["deep-research"] }],
            "id": "old-bot", "release": "1.2.3", "category": "Ops",
            "author": { "name": "Ada" }, "license": "MIT",
            "outcomes": ["Ships"], "setupMinutes": 10, "chiefOfStaff": "helper",
            "skills": { "version": 1, "entries": [{
                "name": "deep-research", "description": "Finds things",
                "instructions": "---\nname: deep-research\ndescription: Finds things\n---\nDo it",
                "files": [{ "path": "notes.md", "content": "n" }],
            }]},
        })
    }

    #[test]
    fn legacy_markdown_and_json_packages_preview() {
        let body = upload(&[("botmrr.md", &legacy_markdown())]);
        let details = preview(&body).unwrap();
        assert_eq!(details["details"]["bots"][0]["key"], json!("helper"));

        let envelope =
            json!({ "format": "openmaus.package", "version": 1, "package": legacy_package() });
        let body = upload(&[("crew.openmaus.json", &envelope.to_string())]);
        let details = preview(&body).unwrap();
        let details = &details["details"];
        assert_eq!(details["scope"], json!("department"));
        assert_eq!(details["bots"][0]["lead"], json!(true));
        assert_eq!(
            details["skills"],
            json!([{ "name": "deep-research", "description": "Finds things" }])
        );
    }

    #[test]
    fn legacy_packages_reject_broken_definitions() {
        let missing_heading = legacy_markdown().replace("## Mission\n", "");
        assert!(preview(&upload(&[("botmrr.md", &missing_heading)])).is_err());

        let unknown =
            json!({ "format": "openmaus.other", "version": 1, "package": legacy_package() });
        assert!(preview(&upload(&[("crew.openmaus.json", &unknown.to_string())])).is_err());

        for patch in [
            ("release", json!("1.2")),
            ("outcomes", json!([])),
            ("setupMinutes", json!(0)),
            ("id", json!("Bad Id")),
        ] {
            let mut package = legacy_package();
            package[patch.0] = patch.1;
            let envelope =
                json!({ "format": "openmaus.package", "version": 1, "package": package });
            assert!(
                preview(&upload(&[("crew.openmaus.json", &envelope.to_string())])).is_err(),
                "accepted patch for {}",
                patch.0
            );
        }

        let mut mismatched = legacy_package();
        mismatched["skills"]["entries"][0]["description"] = json!("Something else");
        let envelope = json!({ "format": "openmaus.package", "version": 1, "package": mismatched });
        assert!(preview(&upload(&[("crew.openmaus.json", &envelope.to_string())])).is_err());

        let oversized = format!("---\nbotmrr: 1\n---\n{}", "x".repeat(1_000_001));
        assert!(matches!(
            preview(&upload(&[("botmrr.md", &oversized)])),
            Err(PreviewError::TooLarge)
        ));
    }

    #[test]
    fn id_and_text_bounds_hold() {
        assert!(key("helper-1", false));
        assert!(!key("", false));
        assert!(!key("Helper", false));
        assert!(!key("-helper", false));
        assert!(!key("a_b", false));
        assert!(key("a_b", true));
        assert_eq!(text("  x  ", 4).unwrap(), "x");
        assert!(text("", 4).is_err());
        assert!(text("toolong", 4).is_err());
    }
}
