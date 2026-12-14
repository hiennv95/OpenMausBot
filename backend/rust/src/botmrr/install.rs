use super::{ManifestKind, PreviewError, Upload, folder, frontmatter, key, text};
use omb_backend::registry::{
    ApprovalSuggestion, BotDraft, FilePackage, RequiredApp, RoomDraft, RoomResponder,
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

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
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Appearance {
    color: String,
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
        let upload: Upload = serde_json::from_slice(body).map_err(|_| PreviewError::Invalid)?;
        let (kind, content, _) = folder(&upload)?;
        Self::parse(kind, content)
    }

    pub(crate) fn parse(kind: ManifestKind, content: &str) -> Result<Self, PreviewError> {
        match kind {
            ManifestKind::Bot => {
                parse_personal_manifest(content).map(|bot| Self::Personal(Box::new(bot)))
            }
            ManifestKind::Team => {
                parse_manifest(content, true).map(|team| Self::Team(Box::new(team)))
            }
            ManifestKind::LegacyJson => {
                #[derive(Deserialize)]
                struct Format<'a> {
                    format: &'a str,
                }
                let input: Format<'_> =
                    serde_json::from_str(content).map_err(|_| PreviewError::Invalid)?;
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
            _ => Err(PreviewError::Unsupported),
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

pub(crate) fn parse_personal_manifest(markdown: &str) -> Result<BotPackage, PreviewError> {
    parse_manifest(markdown, false)
}

fn parse_manifest(markdown: &str, department: bool) -> Result<BotPackage, PreviewError> {
    let mut metadata = frontmatter::read(markdown)?;
    metadata.remove("publisher");
    if !department
        && metadata
            .remove("rooms")
            .is_some_and(|value| !value.as_array().is_some_and(Vec::is_empty))
    {
        return Err(PreviewError::Unsupported);
    }
    for field in [
        "skills",
        "routines",
        "playbooks",
        "presets",
        "connections",
        "examples",
    ] {
        if metadata
            .remove(field)
            .is_some_and(|value| !value.as_array().is_some_and(Vec::is_empty))
        {
            return Err(PreviewError::Unsupported);
        }
    }
    if let Some(agents) = metadata.get_mut("agents").and_then(Value::as_array_mut) {
        for fields in agents.iter_mut().filter_map(Value::as_object_mut) {
            for field in ["skills", "playbooks", "connections"] {
                if fields
                    .get(field)
                    .is_some_and(|value| value.as_array().is_some_and(Vec::is_empty))
                {
                    fields.remove(field);
                }
            }
            if fields.get("recordBrowserSteps") == Some(&Value::Bool(false)) {
                fields.remove("recordBrowserSteps");
            }
        }
    }
    let mut template: BotPackage =
        serde_json::from_value(Value::Object(metadata)).map_err(|_| PreviewError::Invalid)?;
    template.validate(department)?;
    Ok(template)
}

impl BotPackage {
    fn validate(&mut self, department: bool) -> Result<(), PreviewError> {
        if department
            && self
                .team
                .brief
                .as_ref()
                .is_some_and(|brief| !brief.trim().is_empty())
        {
            return Err(PreviewError::Unsupported);
        }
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
        let mut agent_keys = HashSet::new();
        for agent in &mut self.agents {
            agent.key = text(&agent.key, 64)?.to_owned();
            text(&agent.name, 100)?;
            if !key(&agent.key, true)
                || !agent_keys.insert(agent.key.as_str())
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
            mascot_expression: None,
            mascot_body: None,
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
        let parsed = InstallTemplate::parse(ManifestKind::Bot, &md(package())).unwrap();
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
        assert!(InstallTemplate::parse(ManifestKind::Bot, &md(two)).is_err());

        let mut roomed = package();
        roomed["rooms"] = json!([{ "key": "war", "name": "War", "members": ["helper"] }]);
        assert!(matches!(
            InstallTemplate::parse(ManifestKind::Bot, &md(roomed)),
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
        let parsed = InstallTemplate::parse(ManifestKind::Team, &md(manifest)).unwrap();
        assert_eq!(parsed.department(), Some("Dept"));
        let (leader, rooms) = parsed.rooms().unwrap();
        assert_eq!(leader, Some(0));
        assert_eq!(rooms.len(), 1);
        assert_eq!(rooms[0].name, "War");

        let mut briefed = package();
        briefed["team"] = json!({ "brief": "A long lived brief" });
        assert!(matches!(
            InstallTemplate::parse(ManifestKind::Team, &md(briefed)),
            Err(PreviewError::Unsupported)
        ));

        let mut ghost = package();
        ghost["rooms"] = json!([{
            "key": "war", "name": "War", "members": ["ghost"],
            "defaultResponder": { "kind": "mentions" },
        }]);
        ghost["team"] = json!({ "name": "Dept" });
        let parsed = InstallTemplate::parse(ManifestKind::Team, &md(ghost)).unwrap();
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
        let parsed =
            InstallTemplate::parse(ManifestKind::LegacyJson, &document.to_string()).unwrap();
        assert_eq!(parsed.department(), Some("Legacy"));
        assert_eq!(parsed.drafts()[0].mascot_body, Some("cursor"));
        assert_eq!(mascot_body("cat"), "cat");

        let other = json!({ "format": "openmaus.other", "version": 2, "team": {} });
        assert!(matches!(
            InstallTemplate::parse(ManifestKind::LegacyJson, &other.to_string()),
            Err(PreviewError::Unsupported)
        ));
        assert!(matches!(
            InstallTemplate::parse(ManifestKind::LegacyMarkdown, "# Old"),
            Err(PreviewError::Unsupported)
        ));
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
                InstallTemplate::parse(ManifestKind::Bot, &md(manifest)).is_err(),
                "accepted {}",
                patch.0
            );
        }
    }
}
