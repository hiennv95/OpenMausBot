use super::skill_files::{Seed, read_listed};
use super::{
    MANIFEST_LIMIT, ManifestKind, PreviewError, Upload, folder, frontmatter, key, legacy, text,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use omb_backend::registry::{
    ApprovalSuggestion, BotDraft, FilePackage, RequiredApp, RoomDraft, RoomResponder,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

const MAX_SKILLS: usize = 120;
const MAX_AGENT_SKILLS: usize = 30;
const MAX_ROUTINES: usize = 50;
const SKILL_MD_LIMIT: usize = 256 * 1024;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
const MAX_DATE_MS: f64 = 8_640_000_000_000_000.0;

fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

fn valid_skill_name(name: &str) -> bool {
    let mut parts = name.split('-');
    parts.next().is_some_and(|first| {
        !first.is_empty()
            && first
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    }) && parts.all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    }) && name.len() <= 64
}

fn whole(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .filter(|number| number.fract() == 0.0 && number.is_finite())
}

fn clock_time(value: &Value) -> Option<&str> {
    let time = value.as_str()?;
    let bytes = time.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return None;
    }
    let hour: u8 = time[..2].parse().ok()?;
    let minute: u8 = time[3..].parse().ok()?;
    (hour <= 23 && minute <= 59).then_some(time)
}

fn weekday_index(day: &Value) -> Option<u32> {
    if let Some(number) = whole(day) {
        return (0.0..=7.0).contains(&number).then_some(number as u32);
    }
    let name = day.as_str()?.trim().to_ascii_lowercase();
    const DAYS: [&str; 7] = [
        "sunday",
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
    ];
    DAYS.iter()
        .position(|full| name == *full || name == full[..3])
        .map(|index| index as u32)
}

fn daily_weekdays(value: &Value) -> Option<Vec<u32>> {
    let days = value.as_array()?;
    if days.is_empty() || days.len() > 7 {
        return None;
    }
    let mut seen = HashSet::new();
    let mut weekdays = Vec::with_capacity(days.len());
    for day in days {
        let index = weekday_index(day)? % 7;
        if seen.insert(index) {
            weekdays.push(index);
        }
    }
    weekdays.iter().all(|day| *day <= 6).then_some(weekdays)
}

fn interval_weekdays(value: &Value) -> Option<Vec<u32>> {
    let days = value.as_array()?;
    if days.is_empty() || days.len() > 7 {
        return None;
    }
    let mut seen = HashSet::new();
    let mut weekdays = Vec::with_capacity(days.len());
    for day in days {
        let index = whole(day).filter(|number| (0.0..=6.0).contains(number))? as u32;
        if !seen.insert(index) {
            return None;
        }
        weekdays.push(index);
    }
    Some(weekdays)
}

fn routine_schedule(value: &Value) -> Result<(Value, bool), PreviewError> {
    let schedule = value.as_object().ok_or(PreviewError::Invalid)?;
    match schedule.get("type").and_then(Value::as_str) {
        Some("cron") => {
            if schedule
                .keys()
                .any(|field| !["type", "expression", "timeZone"].contains(&field.as_str()))
                || schedule
                    .get("expression")
                    .and_then(Value::as_str)
                    .is_none_or(|expression| {
                        let trimmed = expression.trim();
                        trimmed.is_empty() || utf16_len(trimmed) > 256
                    })
                || schedule
                    .get("timeZone")
                    .and_then(Value::as_str)
                    .is_none_or(|zone| {
                        let trimmed = zone.trim();
                        trimmed.is_empty() || utf16_len(trimmed) > 100
                    })
            {
                return Err(PreviewError::Invalid);
            }
            Err(PreviewError::Unsupported)
        }
        Some("once") => {
            schedule
                .get("at")
                .and_then(whole)
                .filter(|at| at.abs() <= MAX_DATE_MS)
                .ok_or(PreviewError::Invalid)?;
            Ok((json!({ "type": "once", "at": schedule["at"] }), false))
        }
        Some("daily") => {
            let time = schedule
                .get("time")
                .and_then(clock_time)
                .ok_or(PreviewError::Invalid)?;
            let weekdays = schedule
                .get("weekdays")
                .and_then(daily_weekdays)
                .ok_or(PreviewError::Invalid)?;
            Ok((
                json!({ "type": "daily", "time": time, "weekdays": weekdays }),
                true,
            ))
        }
        Some("interval") => {
            let every = schedule
                .get("everyMinutes")
                .and_then(whole)
                .filter(|every| (5.0..=1_440.0).contains(every))
                .ok_or(PreviewError::Invalid)?;
            let anchor = schedule
                .get("anchorAt")
                .and_then(whole)
                .filter(|anchor| (0.0..=MAX_SAFE_INTEGER).contains(anchor))
                .ok_or(PreviewError::Invalid)?;
            let mut normalized =
                json!({ "type": "interval", "everyMinutes": every, "anchorAt": anchor });
            if let Some(weekdays) = schedule.get("weekdays") {
                normalized["weekdays"] =
                    json!(interval_weekdays(weekdays).ok_or(PreviewError::Invalid)?);
            }
            if let Some(window) = schedule.get("window") {
                let bounds = window.as_object().ok_or(PreviewError::Invalid)?;
                let start = bounds
                    .get("start")
                    .and_then(clock_time)
                    .ok_or(PreviewError::Invalid)?;
                let end = bounds
                    .get("end")
                    .and_then(clock_time)
                    .ok_or(PreviewError::Invalid)?;
                if start >= end {
                    return Err(PreviewError::Invalid);
                }
                let span = |time: &str| {
                    time[..2].parse::<u32>().unwrap_or(24) * 60
                        + time[3..].parse::<u32>().unwrap_or(60)
                };
                if span(end) - span(start) < every as u32 {
                    return Err(PreviewError::Invalid);
                }
                normalized["window"] = json!({ "start": start, "end": end });
            }
            if let Some(ends) = schedule.get("endsAt") {
                let end = whole(ends)
                    .filter(|end| (0.0..=MAX_SAFE_INTEGER).contains(end) && *end >= anchor)
                    .ok_or(PreviewError::Invalid)?;
                normalized["endsAt"] = json!(end);
            }
            Ok((normalized, true))
        }
        _ => Err(PreviewError::Invalid),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct BotPackage {
    botmrr: f64,
    id: String,
    #[serde(default = "first_release")]
    release: String,
    pub name: String,
    tagline: String,
    summary: String,
    notes: Option<String>,
    category: String,
    author: Author,
    license: String,
    #[serde(default, rename = "featured")]
    _featured: bool,
    #[serde(default)]
    tags: Vec<String>,
    outcomes: Vec<String>,
    setup_minutes: u16,
    requirements: Requirements,
    team: Team,
    agents: Vec<Agent>,
    #[serde(default)]
    rooms: Vec<Room>,
    #[serde(default)]
    skills: Vec<String>,
    #[serde(default, rename = "skillFiles")]
    skill_files: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    routines: Vec<RawRoutine>,
    #[serde(skip, default)]
    pub skill_entries: Vec<PackageSkill>,
    #[serde(skip, default)]
    pub routine_plans: Vec<PackageRoutine>,
    #[serde(skip, default)]
    pub skipped: Vec<InstallSkip>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Author {
    name: String,
    url: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Requirements {
    apps: Vec<RequiredApp>,
    capabilities: Vec<String>,
    #[serde(default)]
    platforms: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Team {
    name: Option<String>,
    leader: Option<String>,
    brief: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Agent {
    key: String,
    name: String,
    title: Option<String>,
    description: Option<String>,
    soul: Option<String>,
    appearance: Appearance,
    approval: Option<ApprovalSuggestion>,
    #[serde(default)]
    skills: Vec<String>,
    seed: Option<Seed>,
}

#[derive(Deserialize)]
struct RawRoutine {
    key: Value,
    name: Value,
    agent: Value,
    #[serde(default)]
    room: Value,
    prompt: Value,
    #[serde(default, rename = "runOn")]
    run_on: Value,
    schedule: Value,
    #[serde(default, rename = "durationMinutes")]
    duration_minutes: Value,
    #[serde(default, rename = "timeoutMinutes")]
    timeout_minutes: Value,
    #[serde(default)]
    overlap: Value,
    #[serde(default)]
    continuity: Value,
    #[serde(default, rename = "runOnStartup")]
    run_on_startup: Value,
    #[serde(default, rename = "enabledAfterInstall")]
    enabled_after_install: Value,
}

pub(crate) struct PackageSkill {
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    pub source: Option<String>,
    pub files: Vec<(String, String)>,
}

pub(crate) struct PackageRoutine {
    pub name: String,
    pub agent: String,
    pub room: Option<String>,
    pub prompt: String,
    pub run_on: String,
    pub schedule: Value,
    pub same_conversation: bool,
    pub duration_minutes: u16,
    pub timeout_minutes: Option<u16>,
    pub overlap_queue: bool,
    pub continuity: bool,
    pub run_on_startup: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct InstallSkip {
    pub part: String,
    pub reason: &'static str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Appearance {
    color: String,
    mascot_expression: Option<String>,
    mascot_body: Option<String>,
    avatar: Option<String>,
    avatar_crop: Option<Value>,
    #[serde(skip)]
    picture: Option<PackagePicture>,
}

/// A bot's picture out of a package, checked against its declared type and size.
pub(crate) struct PackagePicture {
    pub mime: &'static str,
    pub bytes: Vec<u8>,
    pub crop: &'static str,
}

fn picture_mime(path: &str) -> Option<&'static str> {
    let (name, extension) = path.strip_prefix("avatars/")?.rsplit_once('.')?;
    if name.len() > 64 || !key(name, true) {
        return None;
    }
    match extension {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

impl Appearance {
    /// Reads the picture this look names; returns the size of its encoded form.
    fn load(
        &mut self,
        read: &mut impl FnMut(&str, usize) -> Result<String, PreviewError>,
    ) -> Result<usize, PreviewError> {
        for (field, maximum) in [
            (&mut self.mascot_expression, 80),
            (&mut self.mascot_body, 40),
        ] {
            *field = field
                .take()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty());
            if field
                .as_deref()
                .is_some_and(|value| utf16_len(value) > maximum)
            {
                return Err(PreviewError::Invalid);
            }
        }
        let Some(path) = &self.avatar else {
            return Ok(0);
        };
        let mime = picture_mime(path).ok_or(PreviewError::Invalid)?;
        let uri = read(path, MANIFEST_LIMIT)?;
        if !crate::community_catalog::valid_picture(&uri) {
            return Err(PreviewError::Invalid);
        }
        let data = uri
            .strip_prefix("data:")
            .and_then(|rest| rest.strip_prefix(mime))
            .and_then(|rest| rest.strip_prefix(";base64,"))
            .ok_or(PreviewError::Invalid)?;
        self.picture = Some(PackagePicture {
            mime,
            bytes: STANDARD.decode(data).map_err(|_| PreviewError::Invalid)?,
            crop: match self.avatar_crop.as_ref().and_then(Value::as_str) {
                Some("rounded") => "rounded",
                Some("square") => "square",
                _ => "circle",
            },
        });
        Ok(uri.len())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Room {
    key: String,
    name: String,
    members: Vec<String>,
    bulletin: Option<String>,
    default_responder: Responder,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Responder {
    kind: String,
    agent: Option<String>,
}

pub(crate) enum InstallTemplate {
    Personal(Box<BotPackage>),
    Department(LegacyTeam),
    Team(Box<BotPackage>),
}

impl InstallTemplate {
    pub(crate) fn uploaded(body: &[u8]) -> Result<Self, PreviewError> {
        let upload: Upload = omb_backend::json_input::from_slice(body)
            .map_err(|_| PreviewError::Refused(super::INVALID_BODY.into()))?;
        let (kind, content, files) = folder(&upload)?;
        Self::parse(kind, content, &mut |path, limit| {
            let content = files.get(path).ok_or(PreviewError::Invalid)?;
            if content.len() > limit {
                return Err(PreviewError::TooLarge);
            }
            Ok((*content).to_owned())
        })
    }

    pub(crate) fn parse(
        kind: ManifestKind,
        content: &str,
        read: &mut impl FnMut(&str, usize) -> Result<String, PreviewError>,
    ) -> Result<Self, PreviewError> {
        match kind {
            ManifestKind::Bot => {
                parse_personal_manifest(content, read).map(|bot| Self::Personal(Box::new(bot)))
            }
            ManifestKind::Team | ManifestKind::LegacyMarkdown => {
                parse_manifest(content, kind, read).map(|team| Self::Team(Box::new(team)))
            }
            ManifestKind::LegacyJson => {
                #[derive(Deserialize)]
                struct Format<'a> {
                    format: &'a str,
                    version: Option<f64>,
                }
                let input: Format<'_> =
                    serde_json::from_str(content).map_err(|_| PreviewError::Invalid)?;
                if input.format == "openmaus.package" && input.version == Some(1.0) {
                    #[derive(Deserialize)]
                    struct Envelope<'a> {
                        #[serde(borrow)]
                        package: &'a serde_json::value::RawValue,
                    }
                    let envelope: Envelope<'_> =
                        serde_json::from_str(content).map_err(|_| PreviewError::Invalid)?;
                    let package =
                        omb_backend::json_input::from_slice(envelope.package.get().as_bytes())
                            .map_err(|_| PreviewError::Invalid)?;
                    return parse_v1(package, true).map(|team| Self::Team(Box::new(team)));
                }
                if input.format == "openmaus.package" {
                    return match input.version {
                        Some(version) if version.fract() == 0.0 && version > 3.0 => {
                            Err(PreviewError::Refused(super::NEWER_PACKAGE.into()))
                        }
                        Some(2.0 | 3.0) => {
                            #[derive(Deserialize)]
                            struct Envelope<'a> {
                                #[serde(borrow)]
                                package: &'a serde_json::value::RawValue,
                            }
                            let envelope: Envelope<'_> =
                                serde_json::from_str(content).map_err(|_| PreviewError::Invalid)?;
                            let package = omb_backend::json_input::from_slice(
                                envelope.package.get().as_bytes(),
                            )
                            .map_err(|_| PreviewError::Invalid)?;
                            parse_package_json(package).map(|team| Self::Team(Box::new(team)))
                        }
                        _ => Err(PreviewError::Refused(super::UNSUPPORTED_VERSION.into())),
                    };
                }
                if input.format != "openmaus.team" {
                    return Err(PreviewError::Unsupported);
                }
                let mut document =
                    crate::community_catalog::parse_team_manifest(content.as_bytes())
                        .map_err(|_| PreviewError::Invalid)?;
                let team = serde_json::from_value(document["team"].take())
                    .map_err(|_| PreviewError::Invalid)?;
                Ok(Self::Department(team))
            }
        }
    }

    pub(crate) fn name(&self) -> &str {
        match self {
            Self::Personal(bot) | Self::Team(bot) => &bot.name,
            Self::Department(team) => &team.name,
        }
    }

    pub(crate) fn apps_to_connect(&self) -> usize {
        match self {
            Self::Personal(bot) | Self::Team(bot) => bot.apps_to_connect(),
            Self::Department(_) => 0,
        }
    }

    pub(crate) fn drafts(&self) -> Vec<BotDraft<'_>> {
        match self {
            Self::Personal(bot) | Self::Team(bot) => {
                bot.agents.iter().map(|agent| bot.draft(agent)).collect()
            }
            Self::Department(team) => team.members.iter().map(LegacyMember::draft).collect(),
        }
    }
    pub(crate) fn brief(&self) -> Option<&str> {
        match self {
            Self::Team(team) => team
                .team
                .brief
                .as_deref()
                .filter(|text| !omb_backend::js_data::trim(text).is_empty()),
            _ => None,
        }
    }

    pub(crate) fn department(&self) -> Option<&str> {
        match self {
            Self::Personal(_) => None,
            Self::Department(team) => Some(&team.name),
            Self::Team(team) => Some(team.team.name.as_deref().unwrap_or(&team.name)),
        }
    }

    pub(crate) fn rooms(&self) -> Result<(Option<usize>, Vec<RoomDraft>), PreviewError> {
        match self {
            Self::Team(team) => team.room_drafts(),
            _ => Ok((None, Vec::new())),
        }
    }

    pub(crate) fn room_keys(&self) -> Vec<&str> {
        match self {
            Self::Team(team) => team.rooms.iter().map(|room| room.key.as_str()).collect(),
            _ => Vec::new(),
        }
    }

    pub(crate) fn skills(&self) -> &[PackageSkill] {
        match self {
            Self::Personal(bot) | Self::Team(bot) => &bot.skill_entries,
            Self::Department(_) => &[],
        }
    }

    pub(crate) fn agent_keys(&self) -> Vec<&str> {
        match self {
            Self::Personal(bot) | Self::Team(bot) => {
                bot.agents.iter().map(|agent| agent.key.as_str()).collect()
            }
            Self::Department(_) => Vec::new(),
        }
    }

    /// Each bot's picture, in the order of `drafts`.
    pub(crate) fn pictures(&self) -> Vec<Option<&PackagePicture>> {
        match self {
            Self::Personal(bot) | Self::Team(bot) => bot
                .agents
                .iter()
                .map(|agent| agent.appearance.picture.as_ref())
                .collect(),
            Self::Department(team) => team.members.iter().map(|_| None).collect(),
        }
    }

    pub(crate) fn agent_skill_names(&self, index: usize) -> Vec<&str> {
        match self {
            Self::Personal(bot) | Self::Team(bot) => bot
                .agents
                .get(index)
                .map(|agent| {
                    let mut seen = HashSet::new();
                    agent
                        .skills
                        .iter()
                        .filter(|name| seen.insert(name.as_str()))
                        .map(String::as_str)
                        .collect()
                })
                .unwrap_or_default(),
            Self::Department(_) => Vec::new(),
        }
    }

    pub(crate) fn agent_memory(&self, index: usize) -> Option<&BTreeMap<String, String>> {
        match self {
            Self::Personal(bot) | Self::Team(bot) => bot
                .agents
                .get(index)
                .and_then(|agent| agent.seed.as_ref())
                .map(|seed| &seed.memory)
                .filter(|memory| !memory.is_empty()),
            Self::Department(_) => None,
        }
    }

    pub(crate) fn routine_plans(&self) -> &[PackageRoutine] {
        match self {
            Self::Personal(bot) | Self::Team(bot) => &bot.routine_plans,
            Self::Department(_) => &[],
        }
    }

    pub(crate) fn skipped(&self) -> &[InstallSkip] {
        match self {
            Self::Personal(bot) | Self::Team(bot) => &bot.skipped,
            Self::Department(_) => &[],
        }
    }

    pub(crate) fn package_id(&self) -> Option<&str> {
        match self {
            Self::Personal(bot) | Self::Team(bot) => Some(bot.id.as_str()),
            Self::Department(_) => None,
        }
    }

    pub(crate) fn offered_skills(&self) -> Vec<&str> {
        match self {
            Self::Personal(bot) | Self::Team(bot) => {
                let mut referenced = HashSet::new();
                for agent in &bot.agents {
                    referenced.extend(agent.skills.iter().map(String::as_str));
                }
                bot.skill_entries
                    .iter()
                    .filter(|skill| !referenced.contains(skill.name.as_str()))
                    .map(|skill| skill.name.as_str())
                    .collect()
            }
            Self::Department(_) => Vec::new(),
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct LegacyTeam {
    name: String,
    members: Vec<LegacyMember>,
}

#[derive(Deserialize)]
struct LegacyMember {
    name: String,
    title: String,
    description: String,
    soul: Option<String>,
    appearance: LegacyAppearance,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyAppearance {
    color: String,
    mascot_expression: Option<String>,
    mascot_body: Option<String>,
}

impl LegacyMember {
    fn draft(&self) -> BotDraft<'_> {
        BotDraft {
            name: &self.name,
            title: &self.title,
            description: &self.description,
            soul: self.soul.as_deref().unwrap_or_default(),
            color: &self.appearance.color,
            mascot_expression: self.appearance.mascot_expression.as_deref(),
            mascot_body: self.appearance.mascot_body.as_deref().map(mascot_body),
            picture: None,
            package: None,
        }
    }
}

fn mascot_body(value: &str) -> &str {
    match value {
        "cursor" | "blob" | "circle" | "squircle" | "capsule" | "drop" | "shield" | "hexagon"
        | "diamond" | "star" | "pumpkin" | "ghost" | "witch" | "bat" | "cat" | "skull"
        | "monster" | "mummy" | "vampire" | "spider" | "rocket" | "anaar" | "chakri"
        | "sparkler" | "bomb" | "laddu" | "chakli" | "jalebi" | "katli" | "karanji"
        | "obj-controller" | "obj-barbell" | "obj-mug" | "obj-lightbulb" | "obj-chat"
        | "obj-sprout" | "obj-watering-can" | "obj-book" | "obj-brain" | "obj-bull"
        | "obj-bunny" | "obj-camera" | "obj-cat" | "obj-cloud" | "obj-egg" | "obj-ghost"
        | "obj-magnifier" | "obj-paint-brush" | "obj-palette" | "obj-rocket" | "obj-witch-hat" => {
            value
        }
        _ => "cursor",
    }
}

pub(crate) fn parse_personal_manifest(
    markdown: &str,
    read: &mut impl FnMut(&str, usize) -> Result<String, PreviewError>,
) -> Result<BotPackage, PreviewError> {
    parse_manifest(markdown, ManifestKind::Bot, read)
}

fn parse_manifest(
    markdown: &str,
    kind: ManifestKind,
    read: &mut impl FnMut(&str, usize) -> Result<String, PreviewError>,
) -> Result<BotPackage, PreviewError> {
    let department = kind != ManifestKind::Bot;
    if kind == ManifestKind::LegacyMarkdown && markdown.len() > legacy::MARKDOWN_LIMIT {
        return Err(PreviewError::TooLarge);
    }
    let metadata = if kind == ManifestKind::LegacyMarkdown {
        frontmatter::read_legacy(markdown)?
    } else {
        frontmatter::read(markdown)?
    };
    if kind != ManifestKind::LegacyMarkdown
        && metadata.get("botmrr").and_then(Value::as_f64) != Some(1.0)
    {
        return parse_metadata(metadata, department, read);
    }
    let scope = if department { "department" } else { "bot" };
    legacy::preview_markdown(scope, markdown, metadata.clone())?;
    parse_v1(metadata, department)
}

fn parse_v1(package: Map<String, Value>, department: bool) -> Result<BotPackage, PreviewError> {
    let UpgradedV1 {
        metadata,
        files,
        sources,
    } = upgrade_v1(package)?;
    let mut package = parse_metadata(metadata, department, &mut |path: &str, limit: usize| {
        let body = files.get(path).ok_or(PreviewError::Invalid)?;
        if body.len() > limit {
            return Err(PreviewError::TooLarge);
        }
        Ok(body.clone())
    })?;
    for skill in &mut package.skill_entries {
        skill.source = sources.get(&skill.name).cloned();
    }
    Ok(package)
}

/// A version 2 or 3 package document's `package` as the frontmatter and files of a template folder, as
/// `writeShareFolder` lays it out. Folder defaults (id, release, team name) are not applied: a document carries them.
pub(super) fn package_as_folder(
    mut package: Map<String, Value>,
) -> Result<UpgradedV1, PreviewError> {
    for field in ["botmrr", "skillFiles"] {
        package.remove(field);
    }
    let named = |field: &str| package.get(field).and_then(Value::as_str).is_some();
    if !named("id") || !named("release") {
        return Err(PreviewError::Invalid);
    }
    let (mut files, sources) = match package.remove("skills") {
        Some(skills) => inline_skills(&skills, &mut package)?,
        None => (HashMap::new(), HashMap::new()),
    };
    for agent in package
        .get_mut("agents")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object_mut)
    {
        let key = agent.get("key").and_then(Value::as_str).map(str::to_owned);
        let Some(look) = agent.get_mut("appearance").and_then(Value::as_object_mut) else {
            continue;
        };
        let Some(avatar) = look.remove("avatar") else {
            continue;
        };
        let picture = |field: &str| avatar.get(field).and_then(Value::as_str);
        let (Some(key), Some(mime), Some(data)) = (key, picture("mime"), picture("data")) else {
            return Err(PreviewError::Invalid);
        };
        let extension = match mime {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            _ => return Err(PreviewError::Invalid),
        };
        let path = format!("avatars/{key}.{extension}");
        files.insert(path.clone(), format!("data:{mime};base64,{data}"));
        look.insert("avatar".into(), json!(path));
        match picture("crop") {
            Some("circle") => (),
            Some(crop @ ("rounded" | "square")) => {
                look.insert("avatarCrop".into(), json!(crop));
            }
            _ => return Err(PreviewError::Invalid),
        }
    }
    package.insert("botmrr".into(), json!(2.0));
    Ok(UpgradedV1 {
        metadata: package,
        files,
        sources,
    })
}

fn parse_package_json(package: Map<String, Value>) -> Result<BotPackage, PreviewError> {
    if package
        .get("team")
        .and_then(|team| team.get("name"))
        .and_then(Value::as_str)
        .is_none()
    {
        return Err(PreviewError::Invalid);
    }
    let UpgradedV1 {
        metadata,
        files,
        sources,
    } = package_as_folder(package)?;
    let mut package = parse_metadata(metadata, true, &mut |path: &str, limit: usize| {
        let body = files.get(path).ok_or(PreviewError::Invalid)?;
        if body.len() > limit {
            return Err(PreviewError::TooLarge);
        }
        Ok(body.clone())
    })?;
    for skill in &mut package.skill_entries {
        skill.source = sources.get(&skill.name).cloned();
    }
    Ok(package)
}

fn portable_source(entry: &Value) -> Result<Option<String>, PreviewError> {
    let source = match entry.get("source") {
        None | Some(Value::Null) => return Ok(None),
        Some(source) => source.as_str().ok_or(PreviewError::Invalid)?.trim(),
    };
    let lower = source.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let drive = bytes.first().is_some_and(u8::is_ascii_lowercase)
        && bytes.get(1) == Some(&b':')
        && matches!(bytes.get(2), Some(b'/' | b'\\'));
    if utf16_len(source) > 2_000
        || drive
        || lower.starts_with(['/', '\\'])
        || lower.starts_with("file:")
    {
        return Err(PreviewError::Invalid);
    }
    Ok((!source.is_empty()).then(|| source.to_owned()))
}

/// The fields a version 1 package can hold; pinned Node drops every other one.
fn keep_v1_fields(package: &mut Map<String, Value>) {
    const PACKAGE: [&str; 18] = [
        "id",
        "release",
        "name",
        "tagline",
        "summary",
        "category",
        "author",
        "license",
        "featured",
        "tags",
        "outcomes",
        "setupMinutes",
        "requirements",
        "agents",
        "rooms",
        "routines",
        "playbooks",
        "examples",
    ];
    const AGENT: [&str; 8] = [
        "key",
        "name",
        "title",
        "description",
        "soul",
        "appearance",
        "playbooks",
        "skills",
    ];
    const ROOM: [&str; 5] = ["key", "name", "members", "bulletin", "defaultResponder"];
    package.retain(|field, _| PACKAGE.contains(&field.as_str()));
    for (list, fields) in [("agents", &AGENT[..]), ("rooms", &ROOM[..])] {
        for record in package
            .get_mut(list)
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
            .filter_map(Value::as_object_mut)
        {
            record.retain(|field, _| fields.contains(&field.as_str()));
        }
    }
}

/// The fields a version 2 package (or a folder's frontmatter) can hold; pinned Node's schema drops every other one.
fn keep_known_fields(package: &mut Map<String, Value>) {
    const PACKAGE: [&str; 26] = [
        "botmrr",
        "skillFiles",
        "id",
        "release",
        "name",
        "tagline",
        "summary",
        "notes",
        "category",
        "author",
        "license",
        "featured",
        "tags",
        "outcomes",
        "setupMinutes",
        "publisher",
        "requirements",
        "team",
        "agents",
        "rooms",
        "routines",
        "playbooks",
        "skills",
        "presets",
        "connections",
        "examples",
    ];
    const AGENT: [&str; 13] = [
        "key",
        "name",
        "title",
        "description",
        "soul",
        "appearance",
        "approval",
        "recordBrowserSteps",
        "playbooks",
        "skills",
        "connections",
        "seed",
        "tools",
    ];
    const ROOM: [&str; 5] = ["key", "name", "members", "bulletin", "defaultResponder"];
    const ROUTINE: [&str; 13] = [
        "key",
        "name",
        "agent",
        "room",
        "prompt",
        "runOn",
        "schedule",
        "durationMinutes",
        "timeoutMinutes",
        "overlap",
        "continuity",
        "runOnStartup",
        "enabledAfterInstall",
    ];
    fn records<'a>(
        package: &'a mut Map<String, Value>,
        field: &str,
    ) -> Vec<&'a mut Map<String, Value>> {
        package
            .get_mut(field)
            .and_then(Value::as_array_mut)
            .map(|list| list.iter_mut().filter_map(Value::as_object_mut).collect())
            .unwrap_or_default()
    }
    let keep = |record: &mut Map<String, Value>, fields: &[&str]| {
        record.retain(|field, _| fields.contains(&field.as_str()));
    };
    keep(package, &PACKAGE);
    for (field, fields) in [
        ("author", &["name", "url"][..]),
        ("requirements", &["apps", "capabilities", "platforms"][..]),
        ("team", &["name", "brief", "leader"][..]),
    ] {
        if let Some(record) = package.get_mut(field).and_then(Value::as_object_mut) {
            keep(record, fields);
        }
    }
    if let Some(apps) = package
        .get_mut("requirements")
        .and_then(|requirements| requirements.get_mut("apps"))
        .and_then(Value::as_array_mut)
    {
        for app in apps.iter_mut().filter_map(Value::as_object_mut) {
            keep(app, &["slug", "label", "reason", "optional"]);
        }
    }
    for agent in records(package, "agents") {
        keep(agent, &AGENT);
        if let Some(look) = agent.get_mut("appearance").and_then(Value::as_object_mut) {
            keep(
                look,
                &[
                    "color",
                    "mascotExpression",
                    "mascotBody",
                    "avatar",
                    "avatarCrop",
                ],
            );
        }
        if let Some(seed) = agent.get_mut("seed").and_then(Value::as_object_mut) {
            keep(seed, &["memory"]);
        }
    }
    for room in records(package, "rooms") {
        keep(room, &ROOM);
        if let Some(responder) = room
            .get_mut("defaultResponder")
            .and_then(Value::as_object_mut)
        {
            keep(responder, &["kind", "agent"]);
        }
    }
    for routine in records(package, "routines") {
        keep(routine, &ROUTINE);
    }
}

fn utf16_prefix(text: &str, units: usize) -> &str {
    let mut used = 0;
    for (index, ch) in text.char_indices() {
        used += ch.len_utf16();
        if used > units {
            return &text[..index];
        }
    }
    text
}

pub(super) struct UpgradedV1 {
    pub(super) metadata: Map<String, Value>,
    pub(super) files: HashMap<String, String>,
    sources: HashMap<String, String>,
}

type SkillFiles = HashMap<String, String>;

/// A package's inline skills as the files of a template folder: `skills/<name>/SKILL.md` and the files beside it.
fn inline_skills(
    skills: &Value,
    package: &mut Map<String, Value>,
) -> Result<(SkillFiles, SkillFiles), PreviewError> {
    let mut files = HashMap::new();
    let mut sources = HashMap::new();
    let entries = skills
        .get("entries")
        .and_then(Value::as_array)
        .ok_or(PreviewError::Invalid)?;
    let mut names = Vec::new();
    let mut listed = Map::new();
    for entry in entries {
        let name = entry
            .get("name")
            .and_then(Value::as_str)
            .ok_or(PreviewError::Invalid)?;
        let body = entry
            .get("instructions")
            .and_then(Value::as_str)
            .ok_or(PreviewError::Invalid)?;
        if let Some(source) = portable_source(entry)? {
            sources.insert(name.to_owned(), source);
        }
        let beside = match entry.get("files") {
            None => &[][..],
            Some(files) => files.as_array().ok_or(PreviewError::Invalid)?,
        };
        let mut paths = Vec::with_capacity(beside.len());
        for file in beside {
            let field = |key: &str| {
                file.get(key)
                    .and_then(Value::as_str)
                    .ok_or(PreviewError::Invalid)
            };
            let path = field("path")?;
            files.insert(
                format!("skills/{name}/{path}"),
                field("content")?.to_owned(),
            );
            paths.push(json!(path));
        }
        if !paths.is_empty() {
            listed.insert(name.to_owned(), Value::Array(paths));
        }
        files.insert(format!("skills/{name}/SKILL.md"), body.to_owned());
        names.push(json!(name));
    }
    if !listed.is_empty() {
        package.insert("skillFiles".into(), Value::Object(listed));
    }
    package.insert("skills".into(), Value::Array(names));
    Ok((files, sources))
}

fn upgrade_v1(mut package: Map<String, Value>) -> Result<UpgradedV1, PreviewError> {
    let leader = package.remove("chiefOfStaff");
    let skills = package.remove("skills");
    keep_v1_fields(&mut package);
    let name = package
        .get("name")
        .and_then(Value::as_str)
        .ok_or(PreviewError::Invalid)?;
    let mut team = Map::new();
    team.insert("name".into(), json!(utf16_prefix(name, 60).trim()));
    if let Some(leader) = leader {
        team.insert("leader".into(), leader);
    }
    package.insert("team".into(), Value::Object(team));
    let release = package
        .get("release")
        .and_then(Value::as_str)
        .ok_or(PreviewError::Invalid)?;
    let normalized = release
        .split('.')
        .map(|part| part.parse::<u64>().map(|n| n.to_string()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| PreviewError::Invalid)?
        .join(".");
    package.insert("release".into(), json!(normalized));
    if let Some(routines) = package.get_mut("routines").and_then(Value::as_array_mut) {
        for routine in routines.iter_mut().filter_map(Value::as_object_mut) {
            routine.insert("enabledAfterInstall".into(), json!(false));
        }
    }
    let (files, sources) = match skills {
        Some(skills) => inline_skills(&skills, &mut package)?,
        None => (HashMap::new(), HashMap::new()),
    };
    package.insert("botmrr".into(), json!(2.0));
    Ok(UpgradedV1 {
        metadata: package,
        files,
        sources,
    })
}

fn parse_metadata(
    mut metadata: Map<String, Value>,
    department: bool,
    read: &mut impl FnMut(&str, usize) -> Result<String, PreviewError>,
) -> Result<BotPackage, PreviewError> {
    metadata.remove("publisher");
    keep_known_fields(&mut metadata);
    if !department
        && metadata
            .remove("rooms")
            .is_some_and(|value| !value.as_array().is_some_and(Vec::is_empty))
    {
        return Err(PreviewError::Unsupported);
    }
    for field in ["playbooks", "presets", "connections", "examples"] {
        if metadata
            .remove(field)
            .is_some_and(|value| !value.as_array().is_some_and(Vec::is_empty))
        {
            return Err(PreviewError::Unsupported);
        }
    }
    if let Some(agents) = metadata.get_mut("agents").and_then(Value::as_array_mut) {
        for fields in agents.iter_mut().filter_map(Value::as_object_mut) {
            for field in ["playbooks", "connections"] {
                if fields
                    .remove(field)
                    .is_some_and(|value| !value.as_array().is_some_and(Vec::is_empty))
                {
                    return Err(PreviewError::Unsupported);
                }
            }
            if fields.get("recordBrowserSteps") == Some(&Value::Bool(true))
                || fields
                    .remove("tools")
                    .is_some_and(|tools| !tools["off"].as_array().is_some_and(Vec::is_empty))
            {
                return Err(PreviewError::Unsupported);
            }
            if fields
                .get("skills")
                .is_some_and(|value| value.as_array().is_some_and(Vec::is_empty))
            {
                fields.remove("skills");
            }
            if fields.get("recordBrowserSteps") == Some(&Value::Bool(false)) {
                fields.remove("recordBrowserSteps");
            }
        }
    }
    let mut template: BotPackage =
        serde_json::from_value(Value::Object(metadata)).map_err(|_| PreviewError::Invalid)?;
    template.validate(department)?;
    template.load_files(read)?;
    Ok(template)
}

impl BotPackage {
    fn validate(&mut self, department: bool) -> Result<(), PreviewError> {
        if !(1..=if department { 200 } else { 1 }).contains(&self.agents.len()) {
            return Err(PreviewError::Invalid);
        }
        self.name = text(&self.name, 100)?.to_owned();
        self.id = text(&self.id, 80)?.to_owned();
        text(&self.tagline, 160)?;
        text(&self.summary, 2_000)?;
        text(&self.category, 80)?;
        text(&self.author.name, 100)?;
        text(&self.license, 80)?;
        if self.botmrr != 2.0
            || !key(&self.id, false)
            || !release_version(&self.release)
            || !(1..=240).contains(&self.setup_minutes)
            || self.outcomes.is_empty()
            || self
                .team
                .brief
                .as_ref()
                .is_some_and(|brief| brief.len() > 24_000)
        {
            return Err(PreviewError::Invalid);
        }
        if let Some(name) = &self.team.name {
            text(name, 60)?;
        }
        for (optional, maximum) in [(&self.notes, 4_000), (&self.author.url, 500)] {
            if optional
                .as_ref()
                .is_some_and(|value| value.trim().encode_utf16().count() > maximum)
            {
                return Err(PreviewError::Invalid);
            }
        }
        for (fields, maximum_count, maximum_length) in [
            (&self.tags, 30, 80),
            (&self.outcomes, 12, 240),
            (&self.requirements.capabilities, 20, 80),
            (&self.requirements.platforms, 10, 80),
        ] {
            if fields.len() > maximum_count {
                return Err(PreviewError::Invalid);
            }
            for field in fields {
                text(field, maximum_length)?;
            }
        }
        let mut agent_keys: HashSet<String> = HashSet::new();
        for agent in &mut self.agents {
            agent.key = text(&agent.key, 64)?.to_owned();
            text(&agent.name, 100)?;
            if !key(&agent.key, true)
                || !agent_keys.insert(agent.key.clone())
                || !one_line(&agent.name)
                || agent.title.as_ref().is_some_and(|title| {
                    !one_line(title) || title.trim().encode_utf16().count() > 200
                })
                || agent
                    .description
                    .as_ref()
                    .is_some_and(|value| value.trim().encode_utf16().count() > 4_000)
                || agent.soul.as_ref().is_some_and(|soul| soul.len() > 24_000)
                || !matches!(
                    agent.appearance.color.as_str(),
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
                )
            {
                return Err(PreviewError::Invalid);
            }
        }
        if self
            .team
            .leader
            .as_ref()
            .is_some_and(|leader| !agent_keys.contains(leader.trim()))
        {
            return Err(PreviewError::Invalid);
        }
        if self.requirements.apps.len() > 30 {
            return Err(PreviewError::Invalid);
        }
        for app in &mut self.requirements.apps {
            app.slug = text(&app.slug, 64)?.to_owned();
            if app.slug == "__proto__"
                || app.slug.starts_with('-')
                || !app.slug.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')
                })
            {
                return Err(PreviewError::Invalid);
            }
            app.label = text(&app.label, 100)?.to_owned();
            app.reason = text(&app.reason, 240)?.to_owned();
        }
        let mut named_skills = HashSet::new();
        for name in self
            .skills
            .iter()
            .chain(self.agents.iter().flat_map(|agent| &agent.skills))
        {
            if !valid_skill_name(name) {
                return Err(PreviewError::Invalid);
            }
            named_skills.insert(name.as_str());
        }
        if named_skills.len() > MAX_SKILLS {
            return Err(PreviewError::Invalid);
        }
        for agent in &self.agents {
            if agent.skills.len() > MAX_AGENT_SKILLS {
                return Err(PreviewError::Invalid);
            }
            if let Some(seed) = &agent.seed {
                seed.check()?;
            }
        }
        for (name, paths) in &self.skill_files {
            if !named_skills.contains(name.as_str())
                || paths.iter().any(|path| path.trim().is_empty())
            {
                return Err(PreviewError::Invalid);
            }
        }
        self.validate_routines(&agent_keys)?;
        Ok(())
    }

    fn validate_routines(&mut self, agent_keys: &HashSet<String>) -> Result<(), PreviewError> {
        if self.routines.len() > MAX_ROUTINES {
            return Err(PreviewError::Invalid);
        }
        let rooms: Vec<(String, HashSet<String>)> = self
            .rooms
            .iter()
            .map(|room| {
                (
                    room.key.trim().to_owned(),
                    room.members.iter().cloned().collect(),
                )
            })
            .collect();
        let mut seen: HashSet<String> = HashSet::new();
        let mut plans = Vec::with_capacity(self.routines.len());
        for routine in std::mem::take(&mut self.routines) {
            let raw_key = routine
                .key
                .as_str()
                .filter(|key| !key.trim().is_empty())
                .ok_or(PreviewError::Invalid)?;
            let checked = text(raw_key, 64)?;
            if !key(checked, true) || !seen.insert(checked.to_owned()) {
                return Err(PreviewError::Invalid);
            }
            let name = routine
                .name
                .as_str()
                .filter(|name| !name.trim().is_empty())
                .ok_or(PreviewError::Invalid)?;
            text(name, 80)?;
            let agent = routine
                .agent
                .as_str()
                .filter(|agent| agent_keys.contains(agent.trim()))
                .ok_or(PreviewError::Invalid)?;
            let prompt = routine
                .prompt
                .as_str()
                .filter(|prompt| !prompt.trim().is_empty())
                .ok_or(PreviewError::Invalid)?;
            text(prompt, 20_000)?;
            let run_on = routine
                .run_on
                .as_str()
                .filter(|run| *run == "maus" || *run == "cloud")
                .ok_or(PreviewError::Invalid)?;
            let room = match routine.room {
                Value::Null => None,
                Value::String(ref room) if rooms.iter().any(|(key, _)| key == room.trim()) => {
                    Some(room.trim().to_owned())
                }
                _ => return Err(PreviewError::Invalid),
            };
            if room.is_some() && run_on != "maus" {
                return Err(PreviewError::Invalid);
            }
            let (schedule, repeating) = routine_schedule(&routine.schedule)?;
            let duration = whole(&routine.duration_minutes)
                .filter(|duration| (5.0..=240.0).contains(duration))
                .ok_or(PreviewError::Invalid)? as u16;
            let mut timeout = match routine.timeout_minutes {
                Value::Null => None,
                ref timeout => Some(
                    whole(timeout)
                        .filter(|timeout| (1.0..=1_440.0).contains(timeout))
                        .ok_or(PreviewError::Invalid)? as u16,
                ),
            };
            let mut timeout_skipped = false;
            if timeout.is_some_and(|timeout| !(5..=240).contains(&timeout)) {
                timeout = timeout.map(|timeout| timeout.clamp(5, 240));
                timeout_skipped = true;
            }
            let overlap_queue = match routine.overlap {
                Value::Null => false,
                Value::String(ref overlap) if overlap == "skip" => false,
                Value::String(ref overlap) if overlap == "queue" => true,
                _ => return Err(PreviewError::Invalid),
            };
            let continuity = match routine.continuity {
                Value::Null => false,
                Value::Bool(continuity) => continuity,
                _ => return Err(PreviewError::Invalid),
            };
            if continuity && room.is_some() {
                return Err(PreviewError::Invalid);
            }
            let run_on_startup = match routine.run_on_startup {
                Value::Null => false,
                Value::Bool(startup) => startup,
                _ => return Err(PreviewError::Invalid),
            };
            if !routine.enabled_after_install.is_boolean() {
                return Err(PreviewError::Invalid);
            }
            if let Some(ref room) = room {
                let member = rooms
                    .iter()
                    .find(|(key, _)| key == room)
                    .is_some_and(|(_, members)| members.contains(agent.trim()));
                if !member {
                    self.skipped.push(InstallSkip {
                        part: format!("routines[{checked}]"),
                        reason: "lead_not_in_group_chat",
                    });
                    continue;
                }
            }
            if timeout_skipped {
                self.skipped.push(InstallSkip {
                    part: format!("routines[{checked}].timeoutMinutes"),
                    reason: "run_limit_adjusted",
                });
            }
            let goal = room.is_some();
            plans.push(PackageRoutine {
                name: name.trim().to_owned(),
                agent: agent.trim().to_owned(),
                room,
                prompt: prompt.trim().to_owned(),
                run_on: run_on.to_owned(),
                schedule,
                same_conversation: !goal && repeating,
                duration_minutes: duration,
                timeout_minutes: timeout,
                overlap_queue,
                continuity,
                run_on_startup,
            });
        }
        self.routine_plans = plans;
        Ok(())
    }

    fn skill_document(
        content: &str,
    ) -> Result<(String, String, Option<String>, Option<String>), PreviewError> {
        let mut name = None;
        let mut description = None;
        let mut license = None;
        let mut compatibility = None;
        for line in super::frontmatter::block(content)?.lines() {
            let Some((field, value)) = line.split_once(':') else {
                continue;
            };
            let value = super::unquote_skill_field(value.trim());
            if field.eq_ignore_ascii_case("name") {
                name = Some(value);
            } else if field.eq_ignore_ascii_case("description") {
                description = Some(value);
            } else if field.eq_ignore_ascii_case("license") {
                license = Some(value);
            } else if field.eq_ignore_ascii_case("compatibility") {
                compatibility = Some(value);
            }
        }
        Ok((
            name.ok_or(PreviewError::Invalid)?,
            description.ok_or(PreviewError::Invalid)?,
            license.filter(|value| !value.trim().is_empty()),
            compatibility.filter(|value| !value.trim().is_empty()),
        ))
    }

    fn load_files(
        &mut self,
        read: &mut impl FnMut(&str, usize) -> Result<String, PreviewError>,
    ) -> Result<(), PreviewError> {
        let mut names: Vec<&str> = self
            .skills
            .iter()
            .chain(self.agents.iter().flat_map(|agent| &agent.skills))
            .map(String::as_str)
            .collect();
        names.sort_unstable();
        names.dedup();
        let mut entries = Vec::with_capacity(names.len());
        let mut total = 0;
        for name in names {
            let content = read(&format!("skills/{name}/SKILL.md"), SKILL_MD_LIMIT + 1)?;
            if content.len() > SKILL_MD_LIMIT {
                return Err(PreviewError::TooLarge);
            }
            let (skill, description, license, compatibility) = Self::skill_document(&content)?;
            if !valid_skill_name(&skill)
                || skill.as_str() != name
                || description.trim().is_empty()
                || utf16_len(description.trim()) > 1_024
            {
                return Err(PreviewError::Invalid);
            }
            let files = match self.skill_files.get(name) {
                Some(listed) => read_listed(name, listed, &mut *read)?,
                None => Vec::new(),
            };
            total += content.len() + files.iter().map(|(_, text)| text.len()).sum::<usize>();
            if total > MANIFEST_LIMIT {
                return Err(PreviewError::TooLarge);
            }
            entries.push(PackageSkill {
                name: name.to_owned(),
                description: description.trim().to_owned(),
                instructions: content,
                license,
                compatibility,
                source: None,
                files,
            });
        }
        self.skill_entries = entries;
        for agent in &mut self.agents {
            total += agent.appearance.load(read)?;
            if total > MANIFEST_LIMIT {
                return Err(PreviewError::TooLarge);
            }
        }
        Ok(())
    }

    pub(crate) fn apps_to_connect(&self) -> usize {
        self.requirements.apps.len()
    }

    fn room_drafts(&self) -> Result<(Option<usize>, Vec<RoomDraft>), PreviewError> {
        if self.rooms.len() > 30 {
            return Err(PreviewError::Invalid);
        }
        let indexes: HashMap<_, _> = self
            .agents
            .iter()
            .enumerate()
            .map(|(i, agent)| (agent.key.as_str(), i))
            .collect();
        let index = |key: &str| {
            indexes
                .get(key.trim())
                .copied()
                .ok_or(PreviewError::Invalid)
        };
        let leader = self.team.leader.as_deref().map(index).transpose()?;
        let mut room_keys = HashSet::new();
        let mut drafts = Vec::with_capacity(self.rooms.len());
        for room in &self.rooms {
            let room_key = text(&room.key, 64)?;
            let bulletin = room.bulletin.as_deref().unwrap_or_default().trim();
            if !key(room_key, true)
                || !room_keys.insert(room_key)
                || !(1..=200).contains(&room.members.len())
                || bulletin.encode_utf16().count() > 12_000
            {
                return Err(PreviewError::Invalid);
            }
            let member_indexes = room
                .members
                .iter()
                .map(|member| index(member))
                .collect::<Result<Vec<_>, _>>()?;
            let members: HashSet<_> = member_indexes.iter().copied().collect();
            if member_indexes.len() != members.len() {
                return Err(PreviewError::Invalid);
            }
            let target = || {
                room.default_responder
                    .agent
                    .as_deref()
                    .map(index)
                    .transpose()
                    .and_then(|target| {
                        if target.is_some_and(|i| !members.contains(&i)) {
                            Err(PreviewError::Invalid)
                        } else {
                            Ok(target)
                        }
                    })
            };
            let responder = match room.default_responder.kind.as_str() {
                "mentions" => RoomResponder::Mentions,
                "everyone" => RoomResponder::Everyone,
                "agent" => RoomResponder::Member(target()?.ok_or(PreviewError::Invalid)?),
                "auto" => RoomResponder::Auto(target()?),
                _ => RoomResponder::Member(member_indexes[0]),
            };
            drafts.push(RoomDraft {
                name: text(&room.name, 100)?.to_owned(),
                bulletin: bulletin.to_owned(),
                member_indexes,
                responder,
            });
        }
        Ok((leader, drafts))
    }

    fn draft<'a>(&'a self, agent: &'a Agent) -> BotDraft<'a> {
        BotDraft {
            name: &agent.name,
            title: agent.title.as_deref().unwrap_or_default(),
            description: agent.description.as_deref().unwrap_or_default(),
            soul: agent.soul.as_deref().unwrap_or_default(),
            color: &agent.appearance.color,
            mascot_expression: agent.appearance.mascot_expression.as_deref(),
            mascot_body: agent.appearance.mascot_body.as_deref().map(mascot_body),
            picture: None,
            package: Some(FilePackage {
                id: &self.id,
                name: &self.name,
                release: &self.release,
                required_apps: &self.requirements.apps,
                agent_key: agent.key.trim(),
                suggested_approval: agent.approval,
            }),
        }
    }
}

fn one_line(value: &str) -> bool {
    !value
        .trim()
        .contains(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

fn first_release() -> String {
    "1.0.0".to_owned()
}

fn release_version(value: &str) -> bool {
    let mut parts = value.split('.');
    (0..3).all(|_| {
        parts.next().is_some_and(|part| {
            (1..=6).contains(&part.len())
                && (part == "0" || !part.starts_with('0'))
                && part.bytes().all(|b| b.is_ascii_digit())
        })
    }) && parts.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn md(manifest: Value) -> String {
        format!("---\n{manifest}\n---\n\n# Template\n")
    }

    fn parse(kind: ManifestKind, manifest: &str) -> Result<InstallTemplate, PreviewError> {
        InstallTemplate::parse(kind, manifest, &mut |_, _| Err(PreviewError::Invalid))
    }

    fn skill_md(name: &str, description: &str) -> String {
        format!("---\nname: {name}\ndescription: {description}\n---\n\n# {name}\n")
    }

    fn with_files(
        kind: ManifestKind,
        manifest: Value,
        files: &[(&str, &str)],
    ) -> Result<InstallTemplate, PreviewError> {
        InstallTemplate::parse(kind, &md(manifest), &mut |path, limit| {
            files
                .iter()
                .find(|(name, _)| *name == path)
                .map(|(_, content)| {
                    if content.len() > limit {
                        Err(PreviewError::TooLarge)
                    } else {
                        Ok(content.to_string())
                    }
                })
                .unwrap_or(Err(PreviewError::Invalid))
        })
    }

    fn team_with_room() -> Value {
        let mut manifest = package();
        manifest["team"] = json!({ "name": "Dept", "leader": "helper" });
        manifest["rooms"] = json!([{
            "key": "war", "name": "War", "members": ["helper"], "bulletin": "B",
            "defaultResponder": { "kind": "member", "agent": "helper" },
        }]);
        manifest
    }

    fn bot_routine(key: &str) -> Value {
        json!({
            "key": key, "name": "Daily digest", "agent": "helper",
            "prompt": "Summarize the day", "runOn": "maus",
            "schedule": { "type": "daily", "time": "09:00", "weekdays": [1, 2, 3] },
            "durationMinutes": 30, "enabledAfterInstall": false,
        })
    }

    fn package_json(package: Value, version: f64) -> String {
        json!({ "format": "openmaus.package", "version": version, "package": package }).to_string()
    }

    fn json_package() -> Value {
        let mut package = package();
        package.as_object_mut().unwrap().remove("botmrr");
        package["team"] = json!({ "name": "Crew desk", "leader": "helper" });
        package["agents"][0]["skills"] = json!(["probe"]);
        package["skills"] = json!({ "version": 1, "entries": [
            { "name": "probe", "description": "Checks things", "instructions": skill_md("probe", "Checks things"),
              "files": [{ "path": "notes.md", "content": "Notes" }] },
            { "name": "spare", "description": "Unused", "instructions": skill_md("spare", "Unused") },
        ] });
        package
    }

    #[test]
    fn unknown_fields_are_dropped_as_pinned_node_drops_them() {
        let mut manifest = package();
        manifest["mood"] = json!("sunny");
        manifest["author"]["email"] = json!("ada@example.com");
        manifest["requirements"]["apps"][0]["icon"] = json!("mail.png");
        manifest["team"]["motto"] = json!("Ship");
        manifest["agents"][0]["mood"] = json!("calm");
        manifest["agents"][0]["playbooks"] = json!([]);
        manifest["agents"][0]["connections"] = json!([]);
        manifest["agents"][0]["tools"] = json!({ "off": [] });
        manifest["agents"][0]["recordBrowserSteps"] = json!(false);
        let parsed = parse(ManifestKind::Bot, &md(manifest)).unwrap();
        assert_eq!(parsed.drafts()[0].name, "Helper");
        assert_eq!(parsed.apps_to_connect(), 1);
    }

    #[test]
    fn settings_a_bot_brings_wait_for_their_port() {
        for (field, value) in [
            ("recordBrowserSteps", json!(true)),
            ("tools", json!({ "off": ["browser"] })),
        ] {
            let mut manifest = package();
            manifest["agents"][0][field] = value;
            assert!(
                matches!(
                    parse(ManifestKind::Bot, &md(manifest)),
                    Err(PreviewError::Unsupported)
                ),
                "{field}"
            );
        }
    }

    #[test]
    fn version_2_and_3_package_json_installs_as_a_department() {
        for version in [2.0, 3.0] {
            let parsed = parse(
                ManifestKind::LegacyJson,
                &package_json(json_package(), version),
            )
            .unwrap();
            assert_eq!(parsed.department(), Some("Crew desk"));
            assert_eq!(parsed.skills().len(), 2);
            assert_eq!(parsed.offered_skills(), vec!["spare"]);
            assert_eq!(parsed.agent_skill_names(0), vec!["probe"]);
            let probe = parsed
                .skills()
                .iter()
                .find(|skill| skill.name == "probe")
                .unwrap();
            assert_eq!(
                probe.files,
                vec![("notes.md".to_owned(), "Notes".to_owned())]
            );
        }
        let mut published = json_package();
        published["publisher"] = json!({ "organization": "acme", "name": "Acme" });
        published["botmrr"] = json!(9);
        assert!(parse(ManifestKind::LegacyJson, &package_json(published, 2.0)).is_ok());
    }

    #[test]
    fn package_json_refusals() {
        let refused = |package: Value, version: f64| {
            parse(ManifestKind::LegacyJson, &package_json(package, version))
        };
        let mut no_release = json_package();
        no_release.as_object_mut().unwrap().remove("release");
        assert!(matches!(
            refused(no_release, 2.0),
            Err(PreviewError::Invalid)
        ));
        let mut no_team_name = json_package();
        no_team_name["team"] = json!({ "leader": "helper" });
        assert!(matches!(
            refused(no_team_name, 2.0),
            Err(PreviewError::Invalid)
        ));
        assert!(matches!(
            refused(json_package(), 2.5),
            Err(PreviewError::Refused(message)) if message == crate::botmrr::UNSUPPORTED_VERSION
        ));
        assert!(matches!(
            refused(json_package(), 4.0),
            Err(PreviewError::Refused(message)) if message == crate::botmrr::NEWER_PACKAGE
        ));
        let mut briefed = json_package();
        briefed["team"]["brief"] = json!("é".repeat(12_001));
        assert!(matches!(refused(briefed, 2.0), Err(PreviewError::Invalid)));
    }

    #[test]
    fn a_package_picture_and_mascot_reach_the_draft() {
        let document = |look: Value| {
            let mut package = json_package();
            package["agents"][0]["appearance"] = look;
            json!({ "format": "openmaus.package", "version": 2.0, "package": package }).to_string()
        };
        let parse = |look: Value| {
            InstallTemplate::parse(ManifestKind::LegacyJson, &document(look), &mut |_, _| {
                Err(PreviewError::Invalid)
            })
        };
        let png = "iVBORw0KGgo=";
        let template = parse(json!({
            "color": "blue", "mascotExpression": " happy ", "mascotBody": "unknown-shape",
            "avatar": { "mime": "image/png", "data": png, "crop": "rounded" },
        }))
        .ok()
        .unwrap();
        let picture = template.pictures()[0].unwrap();
        assert_eq!((picture.mime, picture.crop), ("image/png", "rounded"));
        assert_eq!(picture.bytes, b"\x89PNG\r\n\x1a\n");
        let draft = &template.drafts()[0];
        assert_eq!(draft.mascot_expression, Some("happy"));
        assert_eq!(draft.mascot_body, Some("cursor"));
        for bad in [
            json!({ "mime": "image/jpeg", "data": png, "crop": "circle" }),
            json!({ "mime": "image/gif", "data": png, "crop": "circle" }),
            json!({ "mime": "image/png", "data": "aGVsbG8=", "crop": "circle" }),
        ] {
            assert!(parse(json!({ "color": "blue", "avatar": bad })).is_err());
        }
    }

    #[test]
    fn a_picture_path_stays_in_the_pictures_folder() {
        for path in [
            "avatars/../bot.png",
            "avatars/a/b.png",
            "/avatars/a.png",
            "avatars/a.gif",
            "avatars/.png",
            "a.png",
        ] {
            assert_eq!(picture_mime(path), None, "{path}");
        }
        assert_eq!(picture_mime("avatars/lead.jpeg"), Some("image/jpeg"));
    }

    #[test]
    fn package_as_folder_lays_out_pictures_as_writeshare_folder_does() {
        let mut package = json_package();
        package["agents"][0]["appearance"]["avatar"] =
            json!({ "mime": "image/webp", "data": "UklGRg==", "crop": "square" });
        let folder = package_as_folder(package.as_object().unwrap().clone()).unwrap();
        assert_eq!(
            folder.metadata["agents"][0]["appearance"],
            json!({
                "color": "blue", "avatar": "avatars/helper.webp", "avatarCrop": "square",
            })
        );
        assert_eq!(
            folder.files["avatars/helper.webp"],
            "data:image/webp;base64,UklGRg=="
        );
        assert_eq!(folder.files["skills/probe/notes.md"], "Notes");
        assert_eq!(folder.metadata["skills"], json!(["probe", "spare"]));
        assert_eq!(
            folder.metadata["skillFiles"],
            json!({ "probe": ["notes.md"] })
        );
        assert_eq!(folder.metadata["botmrr"], json!(2.0));
    }

    #[test]
    fn skills_install_ungranted_with_validated_documents() {
        let mut manifest = team_with_room();
        manifest["agents"] = json!([{
            "key": "helper", "name": "Helper", "appearance": { "color": "blue" },
            "skills": ["probe", "notes"],
        }]);
        manifest["skills"] = json!(["probe", "notes", "spare"]);
        let files = [
            ("skills/probe/SKILL.md", skill_md("probe", "Checks things")),
            ("skills/notes/SKILL.md", skill_md("notes", "Takes notes")),
            ("skills/spare/SKILL.md", skill_md("spare", "Unused skill")),
        ];
        let files: Vec<(&str, &str)> = files
            .iter()
            .map(|(name, content)| (*name, content.as_str()))
            .collect();
        let parsed = with_files(ManifestKind::Team, manifest, &files).unwrap();
        assert_eq!(parsed.skills().len(), 3);
        assert_eq!(parsed.offered_skills(), vec!["spare"]);
        assert_eq!(parsed.agent_skill_names(0), vec!["probe", "notes"]);

        let mut unknown = team_with_room();
        unknown["agents"] = json!([{
            "key": "helper", "name": "Helper", "appearance": { "color": "blue" },
            "skills": ["ghost"],
        }]);
        assert!(matches!(
            with_files(ManifestKind::Team, unknown, &[]),
            Err(PreviewError::Invalid)
        ));

        let mut bad_name = team_with_room();
        bad_name["skills"] = json!(["Bad_Name"]);
        assert!(matches!(
            with_files(ManifestKind::Team, bad_name, &[]),
            Err(PreviewError::Invalid)
        ));

        let mut mismatched = team_with_room();
        mismatched["skills"] = json!(["probe"]);
        let wrong = skill_md("other", "Checks things");
        assert!(matches!(
            with_files(
                ManifestKind::Team,
                mismatched,
                &[("skills/probe/SKILL.md", wrong.as_str())]
            ),
            Err(PreviewError::Invalid)
        ));

        let mut sidecars = team_with_room();
        sidecars["skills"] = json!(["probe"]);
        sidecars["skillFiles"] = json!({ "probe": ["references/extra.md"] });
        let probe = skill_md("probe", "Checks things");
        let lone = [("skills/probe/SKILL.md", probe.as_str())];
        assert!(matches!(
            with_files(ManifestKind::Team, sidecars.clone(), &lone),
            Err(PreviewError::Invalid)
        ));
        let whole = [lone[0], ("skills/probe/references/extra.md", "More")];
        let parsed = with_files(ManifestKind::Team, sidecars, &whole).unwrap();
        assert_eq!(
            parsed.skills()[0].files,
            [("references/extra.md".to_owned(), "More".to_owned())]
        );
    }

    #[test]
    fn routines_validate_before_any_write() {
        let mut manifest = team_with_room();
        manifest["routines"] = json!([
            bot_routine("daily"),
            {
                "key": "once", "name": "One shot", "agent": "helper",
                "prompt": "Run once", "runOn": "cloud",
                "schedule": { "type": "once", "at": 1_800_000_000_000i64 },
                "durationMinutes": 5, "timeoutMinutes": 600,
                "overlap": "queue", "runOnStartup": true, "enabledAfterInstall": false,
            },
            {
                "key": "goal", "name": "War room", "agent": "helper", "room": "war",
                "prompt": "Coordinate", "runOn": "maus",
                "schedule": { "type": "interval", "everyMinutes": 60, "anchorAt": 1_700_000_000_000i64 },
                "durationMinutes": 30, "enabledAfterInstall": true,
            },
        ]);
        let parsed = with_files(ManifestKind::Team, manifest, &[]).unwrap();
        assert_eq!(parsed.routine_plans().len(), 3);
        assert!(parsed.routine_plans()[0].same_conversation);
        assert!(!parsed.routine_plans()[1].same_conversation);
        assert_eq!(parsed.routine_plans()[1].timeout_minutes, Some(240));
        assert_eq!(parsed.routine_plans()[2].room.as_deref(), Some("war"));
        assert_eq!(
            parsed.skipped(),
            [("routines[once].timeoutMinutes", "run_limit_adjusted")]
                .into_iter()
                .map(|(part, reason)| InstallSkip {
                    part: part.to_owned(),
                    reason,
                })
                .collect::<Vec<_>>()
                .as_slice()
        );

        for broken in [
            json!({"key": "x"}),
            json!({
                "key": "x", "name": "N", "agent": "nobody", "prompt": "P",
                "runOn": "maus",
                "schedule": { "type": "daily", "time": "09:00", "weekdays": [1] },
                "durationMinutes": 30, "enabledAfterInstall": false,
            }),
            json!({
                "key": "x", "name": "N", "agent": "helper", "room": "missing",
                "prompt": "P", "runOn": "maus",
                "schedule": { "type": "daily", "time": "09:00", "weekdays": [1] },
                "durationMinutes": 30, "enabledAfterInstall": false,
            }),
        ] {
            let mut manifest = team_with_room();
            manifest["routines"] = json!([broken]);
            assert!(
                matches!(
                    with_files(ManifestKind::Team, manifest, &[]),
                    Err(PreviewError::Invalid)
                ),
                "accepts {broken}"
            );
        }

        let mut duplicate = team_with_room();
        duplicate["routines"] = json!([bot_routine("same"), bot_routine("same")]);
        assert!(matches!(
            with_files(ManifestKind::Team, duplicate, &[]),
            Err(PreviewError::Invalid)
        ));

        let mut cron = team_with_room();
        cron["routines"] = json!([{
            "key": "c", "name": "C", "agent": "helper", "prompt": "P", "runOn": "maus",
            "schedule": { "type": "cron", "expression": "0 9 * * 1", "timeZone": "UTC" },
            "durationMinutes": 30, "enabledAfterInstall": false,
        }]);
        assert!(matches!(
            with_files(ManifestKind::Team, cron, &[]),
            Err(PreviewError::Unsupported)
        ));

        let mut no_flag = team_with_room();
        let mut routine = bot_routine("daily");
        routine
            .as_object_mut()
            .unwrap()
            .remove("enabledAfterInstall");
        no_flag["routines"] = json!([routine]);
        assert!(matches!(
            with_files(ManifestKind::Team, no_flag, &[]),
            Err(PreviewError::Invalid)
        ));
    }

    #[test]
    fn routine_goal_membership_and_continuity_guards() {
        let mut manifest = team_with_room();
        manifest["agents"] = json!([
            { "key": "helper", "name": "Helper", "appearance": { "color": "blue" } },
            { "key": "scout", "name": "Scout", "appearance": { "color": "green" } },
        ]);
        manifest["rooms"] = json!([{
            "key": "war", "name": "War", "members": ["helper"], "bulletin": "B",
            "defaultResponder": { "kind": "member", "agent": "helper" },
        }]);
        manifest["routines"] = json!([{
            "key": "goal", "name": "War room", "agent": "scout", "room": "war",
            "prompt": "Coordinate", "runOn": "maus",
            "schedule": { "type": "daily", "time": "09:00", "weekdays": ["mon", 7] },
            "durationMinutes": 30, "enabledAfterInstall": false,
        }]);
        let parsed = with_files(ManifestKind::Team, manifest, &[]).unwrap();
        assert!(parsed.routine_plans().is_empty());
        assert_eq!(parsed.skipped().len(), 1);
        assert_eq!(parsed.skipped()[0].part, "routines[goal]");
        assert_eq!(parsed.skipped()[0].reason, "lead_not_in_group_chat");

        let mut cloud = team_with_room();
        let mut goal = json!({
            "key": "goal", "name": "War room", "agent": "helper", "room": "war",
            "prompt": "Coordinate", "runOn": "cloud",
            "schedule": { "type": "daily", "time": "09:00", "weekdays": [1] },
            "durationMinutes": 30, "enabledAfterInstall": false,
        });
        goal["continuity"] = json!(true);
        cloud["routines"] = json!([goal]);
        assert!(matches!(
            with_files(ManifestKind::Team, cloud, &[]),
            Err(PreviewError::Invalid)
        ));
    }

    #[test]
    fn personal_routines_stay_without_rooms() {
        let mut manifest = package();
        manifest["routines"] = json!([bot_routine("daily")]);
        let parsed = with_files(ManifestKind::Bot, manifest, &[]).unwrap();
        assert_eq!(parsed.routine_plans().len(), 1);

        let mut roomed = package();
        let mut goal = bot_routine("goal");
        goal["room"] = json!("war");
        roomed["routines"] = json!([goal]);
        assert!(matches!(
            with_files(ManifestKind::Bot, roomed, &[]),
            Err(PreviewError::Invalid)
        ));
    }

    fn package() -> Value {
        json!({
            "botmrr": 2.0, "id": "crew", "release": "1.0.0", "name": "Crew",
            "tagline": "T", "summary": "S", "category": "Ops",
            "author": { "name": "Ada" }, "license": "MIT", "outcomes": ["Ships"],
            "setupMinutes": 10,
            "requirements": { "apps": [{ "slug": "mail", "label": "Mail", "reason": "Reads" }], "capabilities": ["email"] },
            "team": {},
            "agents": [{
                "key": "helper", "name": "Helper", "title": "Lead", "soul": "Be kind",
                "appearance": { "color": "blue" },
            }],
        })
    }

    #[test]
    fn personal_manifest_parses_to_one_draft() {
        let parsed = parse(ManifestKind::Bot, &md(package())).unwrap();
        assert_eq!(parsed.name(), "Crew");
        assert_eq!(parsed.department(), None);
        assert_eq!(parsed.apps_to_connect(), 1);
        let drafts = parsed.drafts();
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].name, "Helper");
        assert_eq!(drafts[0].soul, "Be kind");
        let (leader, rooms) = parsed.rooms().unwrap();
        assert_eq!(leader, None);
        assert!(rooms.is_empty());

        let mut two = package();
        two["agents"] = json!([
            { "key": "a", "name": "A", "appearance": { "color": "blue" } },
            { "key": "b", "name": "B", "appearance": { "color": "red" } },
        ]);
        assert!(parse(ManifestKind::Bot, &md(two)).is_err());

        let mut roomed = package();
        roomed["rooms"] = json!([{ "key": "war", "name": "War", "members": ["helper"] }]);
        assert!(matches!(
            parse(ManifestKind::Bot, &md(roomed)),
            Err(PreviewError::Unsupported)
        ));
    }

    #[test]
    fn team_manifest_builds_rooms_and_leader() {
        let mut manifest = package();
        manifest["team"] = json!({ "name": "Dept", "leader": "helper" });
        manifest["rooms"] = json!([{
            "key": "war", "name": "War", "members": ["helper"], "bulletin": "B",
            "defaultResponder": { "kind": "member", "agent": "helper" },
        }]);
        let parsed = parse(ManifestKind::Team, &md(manifest)).unwrap();
        assert_eq!(parsed.department(), Some("Dept"));
        let (leader, rooms) = parsed.rooms().unwrap();
        assert_eq!(leader, Some(0));
        assert_eq!(rooms.len(), 1);
        assert_eq!(rooms[0].name, "War");

        let mut briefed = package();
        briefed["team"] = json!({ "brief": "  A long lived brief\n" });
        assert_eq!(
            parse(ManifestKind::Team, &md(briefed.clone()))
                .unwrap()
                .brief(),
            Some("  A long lived brief\n")
        );
        assert_eq!(
            parse(ManifestKind::Bot, &md(briefed.clone()))
                .unwrap()
                .brief(),
            None
        );
        briefed["team"]["brief"] = json!(" \u{feff}\t");
        assert_eq!(
            parse(ManifestKind::Team, &md(briefed)).unwrap().brief(),
            None
        );

        let mut ghost = package();
        ghost["rooms"] = json!([{
            "key": "war", "name": "War", "members": ["ghost"],
            "defaultResponder": { "kind": "mentions" },
        }]);
        ghost["team"] = json!({ "name": "Dept" });
        let parsed = parse(ManifestKind::Team, &md(ghost)).unwrap();
        assert!(parsed.rooms().is_err());
    }

    #[test]
    fn legacy_json_and_mascot_fallbacks() {
        let document = json!({
            "format": "openmaus.team", "version": 2,
            "team": {
                "name": "Legacy", "members": [{
                    "key": "one", "name": "One", "title": "T", "description": "D",
                    "appearance": { "color": "blue", "mascotBody": "unknown-body" },
                }],
            },
        });
        let parsed = parse(ManifestKind::LegacyJson, &document.to_string()).unwrap();
        assert_eq!(parsed.department(), Some("Legacy"));
        assert_eq!(parsed.drafts()[0].mascot_body, Some("cursor"));
        assert_eq!(mascot_body("cat"), "cat");

        let other = json!({ "format": "openmaus.other", "version": 2, "team": {} });
        assert!(matches!(
            parse(ManifestKind::LegacyJson, &other.to_string()),
            Err(PreviewError::Unsupported)
        ));
        assert!(matches!(
            parse(ManifestKind::LegacyMarkdown, "# Old"),
            Err(PreviewError::Refused(_))
        ));
    }

    fn v1_markdown(package: &Value) -> String {
        let headings = [
            "Activation",
            "Mission",
            "Outcomes",
            "Connections",
            "Team",
            "Chief of Staff",
            "Completion rule",
        ]
        .map(|heading| format!("## {heading}\n"))
        .join("\n");
        format!("---\n{package}\n---\n\n{headings}")
    }

    fn v1_package() -> Value {
        json!({
            "botmrr": 1, "id": "signal-desk", "release": "01.0.2", "name": "Signal desk", "tagline": "T", "summary": "S",
            "category": "Research", "author": { "name": "A" }, "license": "MIT", "outcomes": ["O"], "setupMinutes": 4,
            "requirements": { "apps": [], "capabilities": [] }, "chiefOfStaff": "scout",
            "agents": [{
                "key": "scout", "name": "Scout", "title": "T", "description": "D", "appearance": { "color": "cyan" },
                "approval": "auto", "modelSelection": { "model": "untrusted" }, "skills": ["check"],
            }],
            "skills": { "version": 1, "entries": [{
                "name": "check", "description": "Checks things", "instructions": skill_md("check", "Checks things"),
            }] },
            "unknown": true,
        })
    }

    #[test]
    fn legacy_markdown_installs_as_a_department() {
        let markdown = v1_markdown(&v1_package());
        for kind in [ManifestKind::LegacyMarkdown, ManifestKind::Team] {
            let parsed = parse(kind, &markdown).unwrap();
            assert_eq!(parsed.department(), Some("Signal desk"));
            assert_eq!(parsed.rooms().unwrap().0, Some(0));
            assert_eq!(parsed.skills()[0].description, "Checks things");
            let drafts = parsed.drafts();
            let package = drafts[0].package.as_ref().unwrap();
            assert_eq!(package.release, "1.0.2");
            assert!(package.suggested_approval.is_none());
        }
        assert_eq!(
            parse(ManifestKind::Bot, &markdown).unwrap().department(),
            None
        );
    }

    #[test]
    fn legacy_markdown_guards() {
        let markdown = v1_markdown(&v1_package());
        assert!(
            parse(
                ManifestKind::LegacyMarkdown,
                &markdown.replace("## Mission", "Mission")
            )
            .is_err()
        );
        let mut newer = v1_package();
        newer["botmrr"] = json!(2);
        assert!(parse(ManifestKind::LegacyMarkdown, &v1_markdown(&newer)).is_err());
        assert!(matches!(
            parse(
                ManifestKind::LegacyMarkdown,
                &format!("{markdown}{}", "x".repeat(1_000_000))
            ),
            Err(PreviewError::TooLarge)
        ));
        let mut beside = v1_package();
        beside["skills"]["entries"][0]["source"] = json!("https://example.com/check");
        beside["skills"]["entries"][0]["files"] = json!([{ "path": "a.md", "content": "A" }]);
        let parsed = parse(ManifestKind::LegacyMarkdown, &v1_markdown(&beside)).unwrap();
        assert_eq!(
            parsed.skills()[0].source.as_deref(),
            Some("https://example.com/check")
        );
        assert_eq!(parsed.skills()[0].files.len(), 1);
        for source in ["/etc/passwd", "file:///x", "C:\\x", "\\\\host\\x"] {
            beside["skills"]["entries"][0]["source"] = json!(source);
            assert!(
                parse(ManifestKind::LegacyMarkdown, &v1_markdown(&beside)).is_err(),
                "{source}"
            );
        }
        let mut playbooks = v1_package();
        playbooks["playbooks"] = json!([{ "key": "p" }]);
        assert!(matches!(
            parse(ManifestKind::LegacyMarkdown, &v1_markdown(&playbooks)),
            Err(PreviewError::Unsupported)
        ));
        let mut described = v1_package();
        described["skills"]["entries"][0]["description"] = json!("Something else");
        assert!(parse(ManifestKind::LegacyMarkdown, &v1_markdown(&described)).is_err());
    }

    #[test]
    fn version_and_identity_guards() {
        assert!(release_version("1.0.0"));
        assert!(!release_version("0.2"));
        assert!(!release_version("1.02.0"));
        assert!(!release_version("1.0.0.0"));
        assert!(!release_version("v1"));

        for patch in [
            ("botmrr", json!(1.0)),
            ("id", json!("Bad Id")),
            ("setupMinutes", json!(0)),
            ("outcomes", json!([])),
        ] {
            let mut manifest = package();
            manifest[patch.0] = patch.1;
            assert!(
                parse(ManifestKind::Bot, &md(manifest)).is_err(),
                "accepted {}",
                patch.0
            );
        }
    }
}
