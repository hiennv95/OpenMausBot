use super::{ManifestKind, PreviewError, frontmatter, key, preview_manifest};
use base64::{Engine, engine::general_purpose::STANDARD};
use omb_backend::{registry::RequiredApp, template_privacy::TemplatePrivacy};
use serde_json::{Map, Value, json};
use std::{
    borrow::Cow,
    collections::{BTreeSet, HashMap, HashSet},
};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

const OUTCOME: &str = "Recreate this team without copying chat history or private settings.";
pub(crate) const MAX_MARKDOWN: usize = 1024 * 1024;
pub(crate) const MAX_FILES_BYTES: usize = 4 * 1024 * 1024;
const AGENT_MAX_SKILLS: usize = 30;
const PACKAGE_MAX_SKILLS: usize = 120;
const MAX_APPS: usize = 30;

pub(crate) fn plain_tagline(scope: &str) -> String {
    format!(
        "A {} shared from MausBot.",
        if scope == "bot" { "bot" } else { "department" }
    )
}

fn plain_summary(scope: &str) -> &'static str {
    if scope == "bot" {
        "Shared from MausBot. The bot arrives as a new copy with its skills and routines; routines start paused and chat history never travels."
    } else {
        "Shared from MausBot. Its bots, skills, group chats and routines arrive as new copies; routines start paused and chat history never travels."
    }
}

pub(crate) struct Picture {
    pub mime: &'static str,
    pub bytes: Vec<u8>,
}

pub(crate) struct Installed {
    pub id: String,
    pub agent_key: String,
    pub apps: Vec<RequiredApp>,
}

#[derive(Default)]
pub(crate) struct SkillIn {
    pub name: String,
    pub text: String,
    pub files: Vec<(String, String)>,
}

/// A bot as the package builder reads it: the stored record, its skills and its picture, read by the caller.
#[derive(Default)]
pub(crate) struct BotIn {
    pub id: String,
    pub name: String,
    pub title: String,
    pub description: String,
    pub soul: String,
    pub color: String,
    pub mascot_expression: Option<String>,
    pub mascot_body: Option<String>,
    pub chief: bool,
    pub record_browser_steps: bool,
    pub installed: Option<Installed>,
    /// A picture ready to travel with its crop, or the reason it cannot.
    pub avatar: Option<Result<(Picture, &'static str), &'static str>>,
    pub picture_url: Option<String>,
    pub skills: Vec<SkillIn>,
    pub uses: Vec<String>,
    pub tools_off: Vec<String>,
}

#[derive(Default)]
pub(crate) enum Responder {
    Member(String),
    Everyone,
    Auto(Option<String>),
    #[default]
    Mentions,
}

#[derive(Default)]
pub(crate) struct RoomIn {
    pub id: String,
    pub name: String,
    pub members: Vec<String>,
    pub bulletin: String,
    pub responder: Responder,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Target {
    #[default]
    Bot,
    Goal,
    Message,
}

#[derive(Default)]
pub(crate) struct RoutineIn {
    pub id: String,
    pub name: String,
    pub bot_id: String,
    pub target: Target,
    pub group_id: Option<String>,
    pub prompt: String,
    pub run_on: Value,
    pub schedule: Value,
    pub duration_minutes: Value,
    pub timeout_minutes: Option<Value>,
    pub queue: bool,
    pub continuity: bool,
    pub run_on_startup: bool,
    pub has_attachments: bool,
}

pub(crate) struct Skip {
    pub part: String,
    pub reason: &'static str,
}

#[derive(Default)]
pub(crate) struct Input {
    /// The department's name; none for one bot.
    pub section: Option<String>,
    pub bots: Vec<BotIn>,
    pub rooms: Vec<RoomIn>,
    pub routines: Vec<RoutineIn>,
    pub brief: Option<String>,
    pub skipped: Vec<Skip>,
    pub file_skips: Vec<String>,
}

pub(crate) struct Draft {
    pub id: String,
    pub slug: String,
    pub scope: &'static str,
    pub card: Value,
    pub details: Value,
    pub markdown: String,
    pub files: Vec<(String, Vec<u8>)>,
}

fn cut(text: &str, maximum: usize) -> &str {
    let mut size = 0;
    for (offset, ch) in text.char_indices() {
        size += ch.len_utf16();
        if size > maximum {
            return &text[..offset];
        }
    }
    text
}

fn first_line(text: &str, maximum: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    if line.encode_utf16().count() > maximum {
        format!("{}…", cut(line, maximum - 1).trim_end())
    } else {
        line.to_owned()
    }
}

fn stem(value: &str) -> String {
    let folded: String = value
        .nfkd()
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .collect::<String>()
        .to_lowercase();
    let mut out = String::new();
    let mut gap = false;
    for c in folded.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if gap && !out.is_empty() {
                out.push('-');
            }
            gap = false;
            out.push(c);
        } else {
            gap = true;
        }
    }
    out.truncate(48);
    out
}

/// `portableKey` in `package-export.ts`.
fn portable_key(value: &str, fallback: &str, used: &mut HashSet<String>) -> String {
    let mut base = stem(value);
    if base.is_empty() {
        base = fallback.to_owned();
    }
    let mut candidate = base.clone();
    let mut suffix = 2;
    while used.contains(&candidate) {
        candidate = format!("{base}-{suffix}");
        suffix += 1;
    }
    used.insert(candidate.clone());
    candidate
}

/// `stableKeys` in `package-export.ts`, without recorded keys: a package a bot came from keeps that bot's key.
fn stable_keys(records: &[(&str, &str, Option<&str>)], fallback: &str) -> HashMap<String, String> {
    let mut used: HashSet<String> = HashSet::new();
    let mut keys: HashMap<String, String> = HashMap::new();
    for (id, _, installed) in records {
        let Some(candidate) = installed else {
            continue;
        };
        if keys.contains_key(*id)
            || candidate.len() > 64
            || !key(candidate, true)
            || used.contains(*candidate)
        {
            continue;
        }
        keys.insert((*id).to_owned(), (*candidate).to_owned());
        used.insert((*candidate).to_owned());
    }
    for (index, (id, name, _)) in records.iter().enumerate() {
        if !keys.contains_key(*id) {
            let made = portable_key(name, &format!("{fallback}-{}", index + 1), &mut used);
            keys.insert((*id).to_owned(), made);
        }
    }
    keys
}

fn same_skill(a: &SkillIn, b: &SkillIn) -> bool {
    a.text == b.text && a.files == b.files
}

fn skip_words(reason: &str) -> &'static str {
    match reason {
        "picture_too_large" => "a picture over 64 KB",
        "picture_invalid" => "a picture that couldn't be read",
        "files_not_shared" => "files attached to a routine",
        "lead_not_in_group_chat" => "a group chat goal whose lead isn't in the chat",
        "skill_changed" => "a skill that changed while it was being shared",
        "skill_conflict" => "a skill two bots have in different versions",
        "bot_skill_limit" => "skills past a bot's limit",
        "team_skill_limit" => "skills past the department's limit",
        "skill_off" => "skills switched off on the bot",
        _ => "an item that can't be shared",
    }
}

/// `portableSchedule`: none for what never travels (event and limit-reset schedules).
fn portable_schedule(schedule: &Value) -> Option<Value> {
    let field = |name: &str| schedule.get(name).cloned().unwrap_or(Value::Null);
    match schedule["type"].as_str()? {
        "once" => Some(json!({ "type": "once", "at": field("at") })),
        "cron" => Some(schedule.clone()),
        "interval" => {
            let mut out = Map::new();
            out.insert("type".into(), json!("interval"));
            out.insert("everyMinutes".into(), field("everyMinutes"));
            out.insert("anchorAt".into(), field("anchorAt"));
            for name in ["weekdays", "window", "endsAt"] {
                if let Some(value) = schedule.get(name) {
                    out.insert(name.into(), value.clone());
                }
            }
            Some(Value::Object(out))
        }
        "daily" => Some(json!({
            "type": "daily", "time": field("time"), "weekdays": field("weekdays"),
        })),
        _ => None,
    }
}

fn extension(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/webp" => "webp",
        _ => "jpg",
    }
}

fn fit_skills<'a>(
    bots: &'a [BotIn],
    keys: &HashMap<String, String>,
    skipped: &mut Vec<Skip>,
) -> Vec<Vec<&'a SkillIn>> {
    let mut first: HashMap<&str, &SkillIn> = HashMap::new();
    let mut conflicted: BTreeSet<&str> = BTreeSet::new();
    for skill in bots.iter().flat_map(|bot| &bot.skills) {
        match first.get(skill.name.as_str()) {
            None => {
                first.insert(&skill.name, skill);
            }
            Some(earlier) if !same_skill(earlier, skill) => {
                conflicted.insert(&skill.name);
            }
            Some(_) => {}
        }
    }
    for name in &conflicted {
        skipped.push(Skip {
            part: format!("skills[{name}]"),
            reason: "skill_conflict",
        });
    }
    let mut fitted: Vec<Vec<&SkillIn>> = Vec::new();
    for bot in bots {
        let own: Vec<&SkillIn> = bot
            .skills
            .iter()
            .filter(|skill| !conflicted.contains(skill.name.as_str()))
            .collect();
        let mut ranked = own.clone();
        ranked.sort_by(|a, b| a.name.cmp(&b.name));
        for skill in ranked.iter().skip(AGENT_MAX_SKILLS) {
            skipped.push(Skip {
                part: format!("agents[{}].skills[{}]", keys[&bot.id], skill.name),
                reason: "bot_skill_limit",
            });
        }
        let kept: HashSet<&str> = ranked
            .iter()
            .take(AGENT_MAX_SKILLS)
            .map(|skill| skill.name.as_str())
            .collect();
        fitted.push(
            own.into_iter()
                .filter(|skill| kept.contains(skill.name.as_str()))
                .collect(),
        );
    }
    let names: BTreeSet<&str> = fitted
        .iter()
        .flatten()
        .map(|skill| skill.name.as_str())
        .collect();
    if names.len() > PACKAGE_MAX_SKILLS {
        let left: BTreeSet<&str> = names.into_iter().skip(PACKAGE_MAX_SKILLS).collect();
        for name in &left {
            skipped.push(Skip {
                part: format!("skills[{name}]"),
                reason: "team_skill_limit",
            });
        }
        for list in &mut fitted {
            list.retain(|skill| !left.contains(skill.name.as_str()));
        }
    }
    fitted
}

fn responder(room: &RoomIn, keys: &HashMap<String, String>, members: &[String]) -> Value {
    match &room.responder {
        Responder::Member(id) if keys.contains_key(id) => {
            json!({ "kind": "agent", "agent": keys[id] })
        }
        Responder::Everyone => json!({ "kind": "everyone" }),
        Responder::Auto(fallback) => {
            let lead = fallback.as_ref().and_then(|id| keys.get(id));
            json!({ "kind": "agent", "agent": lead.unwrap_or(&members[0]) })
        }
        _ => json!({ "kind": "mentions" }),
    }
}

/// `createTeamPackageExport` and the share host's `build`, for one bot or one department, as the template folder
/// `writeShareFolder` makes of it.
pub(crate) fn export(
    input: Input,
    id: String,
    mut privacy: TemplatePrivacy<'_>,
) -> Result<Draft, PreviewError> {
    let Input {
        section,
        bots,
        rooms,
        routines,
        brief,
        mut skipped,
        file_skips,
    } = input;
    let department = section.is_some();
    let scope = if department { "department" } else { "bot" };
    if bots.is_empty() || (!department && bots.len() != 1) {
        return Err(PreviewError::Refused(
            "This department has no bots to share.".into(),
        ));
    }
    let team = section.as_deref().unwrap_or_default().trim().to_owned();
    let lead = (!department).then(|| &bots[0]);
    let display_name = match lead {
        Some(lead) => lead.name.trim().to_owned(),
        None => team.clone(),
    };
    let display_name = if display_name.is_empty() {
        "General".to_owned()
    } else {
        display_name
    };

    let installed: HashSet<Option<&str>> = bots
        .iter()
        .map(|bot| bot.installed.as_ref().map(|package| package.id.as_str()))
        .collect();
    let inherited = if installed.len() == 1 {
        installed.into_iter().next().flatten()
    } else {
        None
    };
    let package_id = match inherited {
        Some(id) => id.to_owned(),
        None => portable_key(
            if team.is_empty() {
                &display_name
            } else {
                &team
            },
            "team",
            &mut HashSet::new(),
        ),
    };
    if !key(&package_id, false) || package_id != privacy.field(&package_id) {
        return Err(PreviewError::Invalid);
    }
    let keys = stable_keys(
        &bots
            .iter()
            .map(|bot| {
                (
                    bot.id.as_str(),
                    bot.name.as_str(),
                    bot.installed
                        .as_ref()
                        .filter(|package| package.id == package_id)
                        .map(|package| package.agent_key.as_str()),
                )
            })
            .collect::<Vec<_>>(),
        "bot",
    );
    for agent_key in keys.values() {
        if *agent_key != privacy.field(agent_key) {
            return Err(PreviewError::Invalid);
        }
    }

    let fitted = fit_skills(&bots, &keys, &mut skipped);
    let mut package_skills: Vec<&SkillIn> = Vec::new();
    for skill in fitted.iter().flatten().copied() {
        if !package_skills.iter().any(|known| known.name == skill.name) {
            package_skills.push(skill);
        }
    }

    let mut requirements: Vec<RequiredApp> = Vec::new();
    for app in bots
        .iter()
        .filter_map(|bot| bot.installed.as_ref())
        .flat_map(|package| &package.apps)
    {
        let app = RequiredApp {
            slug: app.slug.clone(),
            label: app.label.clone(),
            reason: app.reason.clone(),
            optional: app.optional,
        };
        match requirements.iter_mut().find(|known| known.slug == app.slug) {
            Some(known) if known.optional == Some(true) && app.optional != Some(true) => {
                *known = app;
            }
            Some(_) => {}
            None => requirements.push(app),
        }
    }
    if requirements.len() > MAX_APPS {
        return Err(PreviewError::Invalid);
    }
    let requirement_count = requirements.len();
    let mut apps: Vec<Value> = Vec::new();
    for app in &requirements {
        if app.slug != privacy.field(&app.slug) {
            return Err(PreviewError::Invalid);
        }
        let label = privacy.field(&app.label);
        let reason = privacy.field(&app.reason);
        let mut shown = json!({ "slug": app.slug, "label": label, "reason": reason });
        if let Some(optional) = app.optional {
            shown["optional"] = json!(optional);
        }
        apps.push(shown);
    }
    let mut slugs: HashSet<String> = requirements.iter().map(|app| app.slug.clone()).collect();
    for bot in &bots {
        for name in &bot.uses {
            let mut slug = stem(name);
            if slug.is_empty() {
                slug = "template".to_owned();
            }
            if slugs.contains(&slug) || apps.len() >= MAX_APPS {
                continue;
            }
            slugs.insert(slug.clone());
            let users = bots
                .iter()
                .filter(|each| each.uses.contains(name))
                .map(|each| each.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let mut chars = name.chars();
            let label: String = chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect())
                .unwrap_or_default();
            let shown_label = privacy.field(cut(&label, 100));
            let reason = format!("Used by {users}");
            let shown_reason = privacy.field(cut(&reason, 240));
            apps.push(json!({
                "slug": slug, "label": shown_label, "reason": shown_reason, "optional": true,
            }));
        }
    }

    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut agents: Vec<Value> = Vec::new();
    let mut shown: Vec<Value> = Vec::new();
    let mut team_sections: Vec<String> = Vec::new();
    let mut agent_names: HashMap<&str, String> = HashMap::new();
    for (index, bot) in bots.iter().enumerate() {
        let agent_key = &keys[&bot.id];
        let mut appearance = Map::new();
        appearance.insert("color".into(), json!(bot.color));
        if let Some(value) = &bot.mascot_expression {
            appearance.insert("mascotExpression".into(), json!(value));
        }
        if let Some(value) = &bot.mascot_body {
            appearance.insert("mascotBody".into(), json!(value));
        }
        match &bot.avatar {
            Some(Ok((picture, crop))) => {
                let path = format!("avatars/{agent_key}.{}", extension(picture.mime));
                appearance.insert("avatar".into(), json!(path));
                if *crop != "circle" {
                    appearance.insert("avatarCrop".into(), json!(crop));
                }
                files.push((path, picture.bytes.clone()));
            }
            Some(Err(reason)) => skipped.push(Skip {
                part: format!("agents[{agent_key}].appearance.avatar"),
                reason,
            }),
            None => {}
        }
        let name = privacy.field(bot.name.trim()).trim().to_owned();
        let title = privacy.field(bot.title.trim());
        let description = privacy.field(bot.description.trim());
        let soul = privacy.field(bot.soul.trim());
        let mut agent = Map::new();
        agent.insert("key".into(), json!(agent_key));
        agent.insert("name".into(), json!(name));
        for (field, value) in [
            ("title", &title),
            ("description", &description),
            ("soul", &soul),
        ] {
            if !value.is_empty() {
                agent.insert(field.into(), json!(value));
            }
        }
        agent.insert("appearance".into(), Value::Object(appearance.clone()));
        if bot.record_browser_steps {
            agent.insert("recordBrowserSteps".into(), json!(true));
        }
        let names: Vec<&str> = fitted[index]
            .iter()
            .map(|skill| skill.name.as_str())
            .collect();
        if !names.is_empty() {
            agent.insert("skills".into(), json!(names));
        }
        if !bot.tools_off.is_empty() {
            agent.insert("tools".into(), json!({ "off": bot.tools_off }));
        }
        let heading = if title.is_empty() {
            format!("### {name}")
        } else {
            format!("### {name} ({title})")
        };
        let mut section = vec![heading];
        section.extend(
            [description, soul]
                .into_iter()
                .filter(|part| !part.is_empty()),
        );
        if !names.is_empty() {
            section.push(format!("Skills: {}", names.join(", ")));
        }
        team_sections.push(section.join("\n\n"));
        agent_names.insert(agent_key.as_str(), name.clone());
        if index < 12 {
            let mut card = json!({ "key": agent_key, "name": name, "color": bot.color });
            if let Some(url) = &bot.picture_url {
                card["picture"] = json!(url);
            }
            for (field, value) in [
                ("mascotExpression", &bot.mascot_expression),
                ("mascotBody", &bot.mascot_body),
            ] {
                if let Some(value) = value {
                    card[field] = json!(value);
                }
            }
            shown.push(card);
        }
        agents.push(Value::Object(agent));
    }

    let group_keys = stable_keys(
        &rooms
            .iter()
            .map(|room| (room.id.as_str(), room.name.as_str(), None))
            .collect::<Vec<_>>(),
        "group-chat",
    );
    let mut room_members: HashMap<&str, HashSet<String>> = HashMap::new();
    let mut packed_rooms: Vec<Value> = Vec::new();
    if department {
        for room in &rooms {
            let members: Vec<String> = room
                .members
                .iter()
                .filter_map(|member| keys.get(member).cloned())
                .collect();
            if members.is_empty() {
                continue;
            }
            let room_name = privacy.field(room.name.trim());
            let mut packed = json!({
                "key": group_keys[&room.id], "name": room_name, "members": members,
            });
            if !room.bulletin.is_empty() {
                let bulletin = privacy.field(&room.bulletin);
                packed["bulletin"] = json!(bulletin);
            }
            packed["defaultResponder"] = responder(room, &keys, &members);
            packed_rooms.push(packed);
            room_members.insert(&room.id, members.into_iter().collect());
        }
    }

    let owned: Vec<(&RoutineIn, Value)> = routines
        .iter()
        .filter(|routine| {
            keys.contains_key(&routine.bot_id)
                && routine.target != Target::Message
                && (department
                    || (routine.target == Target::Bot
                        && Some(&routine.bot_id) == lead.map(|l| &l.id)))
                && (routine.target != Target::Goal
                    || routine
                        .group_id
                        .as_deref()
                        .is_some_and(|group| room_members.contains_key(group)))
        })
        .filter_map(|routine| Some((routine, portable_schedule(&routine.schedule)?)))
        .collect();
    let routine_keys = stable_keys(
        &owned
            .iter()
            .map(|(routine, _)| (routine.id.as_str(), routine.name.as_str(), None))
            .collect::<Vec<_>>(),
        "routine",
    );
    let mut packed_routines: Vec<Value> = Vec::new();
    let mut routine_lines: Vec<String> = Vec::new();
    for (routine, schedule) in &owned {
        let routine_key = &routine_keys[&routine.id];
        let agent = &keys[&routine.bot_id];
        let goal = routine.target == Target::Goal;
        let group = routine.group_id.as_deref().unwrap_or_default();
        if goal && !room_members[group].contains(agent) {
            skipped.push(Skip {
                part: format!("routines[{routine_key}]"),
                reason: "lead_not_in_group_chat",
            });
            continue;
        }
        if routine.has_attachments {
            skipped.push(Skip {
                part: format!("routines[{routine_key}].attachments"),
                reason: "files_not_shared",
            });
        }
        let name = privacy.field(routine.name.trim());
        let prompt = privacy.field(&routine.prompt);
        let mut packed = Map::new();
        packed.insert("key".into(), json!(routine_key));
        packed.insert("name".into(), json!(name));
        packed.insert("agent".into(), json!(agent));
        if goal {
            packed.insert("room".into(), json!(group_keys[group]));
        }
        packed.insert("prompt".into(), json!(prompt));
        packed.insert(
            "runOn".into(),
            if goal {
                json!("maus")
            } else {
                routine.run_on.clone()
            },
        );
        packed.insert("schedule".into(), schedule.clone());
        packed.insert("durationMinutes".into(), routine.duration_minutes.clone());
        if let Some(timeout) = &routine.timeout_minutes {
            packed.insert("timeoutMinutes".into(), timeout.clone());
        }
        if routine.queue {
            packed.insert("overlap".into(), json!("queue"));
        }
        if !goal && routine.continuity {
            packed.insert("continuity".into(), json!(true));
        }
        if routine.run_on_startup {
            packed.insert("runOnStartup".into(), json!(true));
        }
        packed.insert("enabledAfterInstall".into(), json!(false));
        routine_lines.push(format!(
            "- {name} (paused until you turn it on): {}",
            cut(prompt.split('\n').next().unwrap_or_default(), 200)
        ));
        packed_routines.push(Value::Object(packed));
    }

    let mut skill_names: Vec<&str> = Vec::new();
    let mut skill_files: Map<String, Value> = Map::new();
    for skill in &package_skills {
        skill_names.push(&skill.name);
        files.push((
            format!("skills/{}/SKILL.md", skill.name),
            privacy.field(&skill.text).into_bytes(),
        ));
        for (path, content) in &skill.files {
            files.push((
                format!("skills/{}/{path}", skill.name),
                content.clone().into_bytes(),
            ));
        }
        if !skill.files.is_empty() {
            skill_files.insert(
                skill.name.clone(),
                json!(skill.files.iter().map(|(path, _)| path).collect::<Vec<_>>()),
            );
        }
    }

    let name = privacy.field(display_name.trim());
    let name = name.trim().to_owned();
    let team_name = privacy.field(
        cut(
            if team.is_empty() {
                &display_name
            } else {
                &team
            },
            60,
        )
        .trim(),
    );
    let tagline = match lead {
        Some(lead) => {
            let line = first_line(
                if lead.title.is_empty() {
                    &lead.description
                } else {
                    &lead.title
                },
                160,
            );
            if line.is_empty() {
                plain_tagline(scope)
            } else {
                line
            }
        }
        None => plain_tagline(scope),
    };
    let tagline = privacy.field(&tagline);
    let summary = match lead
        .map(|lead| lead.description.trim())
        .filter(|text| !text.is_empty())
    {
        Some(text) => cut(text, 2_000).to_owned(),
        None => plain_summary(scope).to_owned(),
    };
    let summary = privacy.field(&summary);
    let brief = brief
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(|text| privacy.field(text));
    let mut team_object = Map::new();
    team_object.insert("name".into(), json!(team_name));
    if let Some(brief) = &brief {
        team_object.insert("brief".into(), json!(brief));
    }
    let chief = bots.iter().find(|bot| department && bot.chief);
    if let Some(chief) = chief {
        team_object.insert("leader".into(), json!(keys[&chief.id]));
    }

    let mut manifest = Map::new();
    manifest.insert("botmrr".into(), json!(2));
    manifest.insert("id".into(), json!(package_id));
    manifest.insert("release".into(), json!("1.0.0"));
    manifest.insert("name".into(), json!(name));
    manifest.insert("tagline".into(), json!(tagline));
    manifest.insert("summary".into(), json!(summary));
    manifest.insert("category".into(), json!("Community"));
    manifest.insert("author".into(), json!({ "name": "Community" }));
    manifest.insert("license".into(), json!("Unspecified"));
    manifest.insert("outcomes".into(), json!([OUTCOME]));
    manifest.insert(
        "setupMinutes".into(),
        json!((bots.len() + requirement_count * 2).clamp(2, 240)),
    );
    manifest.insert(
        "requirements".into(),
        json!({ "apps": apps, "capabilities": [] }),
    );
    manifest.insert("team".into(), Value::Object(team_object));
    manifest.insert("agents".into(), json!(agents));
    if !packed_rooms.is_empty() {
        manifest.insert("rooms".into(), json!(packed_rooms));
    }
    if !packed_routines.is_empty() {
        manifest.insert("routines".into(), json!(packed_routines));
    }
    if !skill_names.is_empty() {
        manifest.insert("skills".into(), json!(skill_names));
    }
    if !skill_files.is_empty() {
        manifest.insert("skillFiles".into(), Value::Object(skill_files));
    }

    let connections = if apps.is_empty() {
        "None. Each person connects their own accounts.".to_owned()
    } else {
        apps.iter()
            .map(|app| {
                format!(
                    "- {}: {}",
                    app["label"].as_str().unwrap_or_default(),
                    app["reason"].as_str().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let activation = if department {
        "Add this department in MausBot with + → Import… and this folder's link, or give this file and its skills folder to any AI agent and ask it to work as these bots."
    } else {
        "Add this bot in MausBot with + → Import… and this folder's link, or give this file and its skills folder to any AI agent and ask it to work as this bot."
    };
    let leader = chief
        .and_then(|chief| agent_names.get(keys[&chief.id].as_str()))
        .cloned()
        .unwrap_or_else(|| "None.".to_owned());
    let routine_text = if routine_lines.is_empty() {
        "None.".to_owned()
    } else {
        routine_lines.join("\n")
    };
    let mut body = vec![
        format!("# {name}"),
        tagline.clone(),
        "## Activation".to_owned(),
        activation.to_owned(),
        "## Mission".to_owned(),
        summary.clone(),
    ];
    if let Some(brief) = &brief {
        body.push("### Department brief".to_owned());
        body.push(brief.clone());
    }
    body.extend([
        "## Outcomes".to_owned(),
        format!("- {OUTCOME}"),
        "## Connections".to_owned(),
        connections,
        "## Team".to_owned(),
        team_sections.join("\n\n"),
        "## Chief of Staff".to_owned(),
        leader,
        "## Routines".to_owned(),
        routine_text,
        "## Completion rule".to_owned(),
        "Nothing here holds chats, memory, keys or passwords. Routines arrive paused, and each app is connected with the person's own account.".to_owned(),
    ]);
    let markdown = format!(
        "---\n{}\n---\n\n{}\n",
        Value::Object(manifest),
        body.join("\n\n")
    );
    if markdown.len() > MAX_MARKDOWN
        || files.iter().map(|(_, bytes)| bytes.len()).sum::<usize>() > MAX_FILES_BYTES
        || files.len() >= 300
    {
        return Err(PreviewError::TooLarge);
    }

    let counts = privacy.counts();
    let mut skips: Vec<String> = skipped
        .iter()
        .map(|skip| format!("{} ({})", skip_words(skip.reason), skip.part))
        .collect();
    skips.extend(file_skips);
    let mut stamp = json!({
        "redacted": privacy.redacted_fields(), "skipped": skips, "avatars": shown,
    });
    if counts.paths + counts.emails + counts.phones + counts.names > 0 {
        stamp["scrubbed"] = json!({ "paths": counts.paths, "emails": counts.emails, "phones": counts.phones, "names": counts.names });
    }
    if privacy.contains_credential() {
        stamp["secret"] = json!(true);
    }
    Draft::reopen_files(id, package_id, scope, markdown, files, stamp)
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

fn picture_mime(path: &str) -> Option<&'static str> {
    if !path.starts_with("avatars/") {
        return None;
    }
    match path.rsplit_once('.').map(|(_, extension)| extension) {
        Some("png") => Some("png"),
        Some("jpg" | "jpeg") => Some("jpeg"),
        Some("webp") => Some("webp"),
        _ => None,
    }
}

impl Draft {
    pub(crate) fn new_id() -> String {
        Uuid::new_v4().simple().to_string()[..16].to_owned()
    }

    pub(crate) fn manifest_name(&self) -> &'static str {
        manifest_name(self.scope)
    }

    /// The stored zip `share-zip.ts` writes: every file under the template's folder name, the manifest last.
    pub(crate) fn zip(&self) -> Vec<u8> {
        let mut entries: Vec<(String, &[u8])> = self
            .files
            .iter()
            .map(|(path, bytes)| (format!("{}/{path}", self.slug), bytes.as_slice()))
            .collect();
        entries.push((
            format!("{}/{}", self.slug, self.manifest_name()),
            self.markdown.as_bytes(),
        ));
        let mut body: Vec<u8> = Vec::new();
        let mut central: Vec<u8> = Vec::new();
        for (filename, bytes) in &entries {
            let name_length = u16::try_from(filename.len()).expect("validated path");
            let size = u32::try_from(bytes.len()).expect("bounded template");
            let checksum = crc32(bytes);
            let offset = u32::try_from(body.len()).expect("bounded template");

            let mut local = [0; 30];
            local[..4].copy_from_slice(b"PK\x03\x04");
            local[4..6].copy_from_slice(&20u16.to_le_bytes());
            local[6..8].copy_from_slice(&0x0800u16.to_le_bytes());
            local[14..18].copy_from_slice(&checksum.to_le_bytes());
            local[18..22].copy_from_slice(&size.to_le_bytes());
            local[22..26].copy_from_slice(&size.to_le_bytes());
            local[26..28].copy_from_slice(&name_length.to_le_bytes());

            let mut header = [0; 46];
            header[..4].copy_from_slice(b"PK\x01\x02");
            header[4..6].copy_from_slice(&20u16.to_le_bytes());
            header[6..32].copy_from_slice(&local[4..]);
            header[42..46].copy_from_slice(&offset.to_le_bytes());

            body.extend_from_slice(&local);
            body.extend_from_slice(filename.as_bytes());
            body.extend_from_slice(bytes);
            central.extend_from_slice(&header);
            central.extend_from_slice(filename.as_bytes());
        }
        let count = u16::try_from(entries.len()).expect("bounded template");
        let mut end = [0; 22];
        end[..4].copy_from_slice(b"PK\x05\x06");
        end[8..10].copy_from_slice(&count.to_le_bytes());
        end[10..12].copy_from_slice(&count.to_le_bytes());
        end[12..16].copy_from_slice(
            &u32::try_from(central.len())
                .expect("bounded template")
                .to_le_bytes(),
        );
        end[16..20].copy_from_slice(
            &u32::try_from(body.len())
                .expect("bounded template")
                .to_le_bytes(),
        );
        body.extend_from_slice(&central);
        body.extend_from_slice(&end);
        body
    }

    #[cfg(test)]
    pub(crate) fn reopen(
        id: String,
        slug: String,
        markdown: String,
        stamp: Value,
    ) -> Result<Self, PreviewError> {
        Self::reopen_files(id, slug, "bot", markdown, Vec::new(), stamp)
    }

    /// Reads a stored template folder back through the preview reader, so what a card and its details show is what an
    /// import of the folder would read.
    pub(crate) fn reopen_files(
        id: String,
        slug: String,
        scope: &'static str,
        markdown: String,
        files: Vec<(String, Vec<u8>)>,
        stamp: Value,
    ) -> Result<Self, PreviewError> {
        let kind = if scope == "bot" {
            ManifestKind::Bot
        } else {
            ManifestKind::Team
        };
        let manifest = frontmatter::read(&markdown)?;
        if manifest.get("id").and_then(Value::as_str) != Some(slug.as_str()) {
            return Err(PreviewError::Invalid);
        }
        let lookup: HashMap<&str, &[u8]> = files
            .iter()
            .map(|(path, bytes)| (path.as_str(), bytes.as_slice()))
            .collect();
        if lookup.len() != files.len() {
            return Err(PreviewError::Invalid);
        }
        let details = preview_manifest(kind, &markdown, |path: &str, _: usize| {
            let bytes = lookup.get(path).ok_or(PreviewError::Invalid)?;
            if let Some(mime) = picture_mime(path) {
                let mut data = format!("data:image/{mime};base64,");
                STANDARD.encode_string(bytes, &mut data);
                return Ok(Cow::Owned(data));
            }
            std::str::from_utf8(bytes)
                .map(Cow::Borrowed)
                .map_err(|_| PreviewError::Invalid)
        })?["details"]
            .take();
        let count = |field: &str| details[field].as_array().map_or(0, Vec::len);
        let avatars = match stamp.get("avatars") {
            Some(avatars) => avatars.clone(),
            None => json!(
                details["bots"]
                    .as_array()
                    .map(|bots| bots
                        .iter()
                        .take(12)
                        .map(|bot| json!({ "key": bot["key"], "name": bot["name"], "color": bot["color"] }))
                        .collect::<Vec<_>>())
                    .unwrap_or_default()
            ),
        };
        let mut card = json!({
            "id": id, "scope": scope, "name": details["name"],
            "tagline": if details["tagline"] == plain_tagline(scope) { json!("") } else { details["tagline"].clone() },
            "avatars": avatars,
            "counts": { "bots": count("bots"), "skills": count("skills"), "routines": count("routines"), "apps": count("apps") },
            "redacted": stamp["redacted"], "skipped": stamp.get("skipped").cloned().unwrap_or_else(|| json!([])),
            "status": "draft", "fallback": "unavailable",
        });
        for key in ["scrubbed", "secret"] {
            if let Some(value) = stamp.get(key) {
                card[key] = value.clone();
            }
        }
        Ok(Self {
            id,
            slug,
            scope,
            card,
            details,
            markdown,
            files,
        })
    }
}

pub(crate) fn manifest_name(scope: &str) -> &'static str {
    if scope == "bot" { "bot.md" } else { "team.md" }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn privacy() -> TemplatePrivacy<'static> {
        TemplatePrivacy::new([], "helper", &[])
    }

    fn bot(id: &str, name: &str) -> BotIn {
        BotIn {
            id: id.to_owned(),
            name: name.to_owned(),
            title: "Lead".to_owned(),
            description: "Does things".to_owned(),
            soul: "Be kind".to_owned(),
            color: "blue".to_owned(),
            ..Default::default()
        }
    }

    fn skill(name: &str, body: &str) -> SkillIn {
        SkillIn {
            name: name.to_owned(),
            text: format!("---\nname: {name}\ndescription: Helps with {name}\n---\n\n{body}\n"),
            files: Vec::new(),
        }
    }

    fn png() -> Picture {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&[0; 16]);
        Picture {
            mime: "image/png",
            bytes,
        }
    }

    fn app(slug: &str, optional: Option<bool>) -> RequiredApp {
        RequiredApp {
            slug: slug.to_owned(),
            label: format!("{slug} app"),
            reason: "Needed".to_owned(),
            optional,
        }
    }

    fn installed(id: &str, agent: &str, apps: Vec<RequiredApp>) -> Option<Installed> {
        Some(Installed {
            id: id.to_owned(),
            agent_key: agent.to_owned(),
            apps,
        })
    }

    #[test]
    fn crc32_matches_the_ieee_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn portable_keys_follow_node() {
        let mut used = HashSet::new();
        assert_eq!(
            portable_key("Crème Brûlée  Team!", "x", &mut used),
            "creme-brulee-team"
        );
        assert_eq!(
            portable_key("Crème Brûlée Team", "x", &mut used),
            "creme-brulee-team-2"
        );
        assert_eq!(
            portable_key("Crème brulee team", "x", &mut used),
            "creme-brulee-team-3"
        );
        assert_eq!(portable_key("!!!", "bot-1", &mut used), "bot-1");
        assert_eq!(portable_key("日本語", "bot-2", &mut used), "bot-2");
        let long = portable_key(&"ab ".repeat(40), "x", &mut HashSet::new());
        assert_eq!(long.len(), 48);
    }

    #[test]
    fn stable_keys_keep_installed_keys_and_never_repeat() {
        let keys = stable_keys(
            &[
                ("a", "Alpha", Some("kept")),
                ("b", "Beta", Some("kept")),
                ("c", "Gamma", Some("Bad Key")),
                ("d", "Alpha", None),
            ],
            "bot",
        );
        assert_eq!(keys["a"], "kept");
        assert_eq!(keys["b"], "beta");
        assert_eq!(keys["c"], "gamma");
        assert_eq!(keys["d"], "alpha");
    }

    #[test]
    fn schedules_travel_except_events_and_limit_resets() {
        assert_eq!(
            portable_schedule(&json!({ "type": "once", "at": 5, "x": 1 })),
            Some(json!({ "type": "once", "at": 5 }))
        );
        assert_eq!(
            portable_schedule(&json!({ "type": "daily", "time": "09:00", "weekdays": [1] })),
            Some(json!({ "type": "daily", "time": "09:00", "weekdays": [1] }))
        );
        assert_eq!(
            portable_schedule(
                &json!({ "type": "interval", "everyMinutes": 5, "anchorAt": 1, "junk": 2 })
            ),
            Some(json!({ "type": "interval", "everyMinutes": 5, "anchorAt": 1 }))
        );
        assert!(portable_schedule(&json!({ "type": "event" })).is_none());
        assert!(portable_schedule(&json!({ "type": "limit_reset" })).is_none());
    }

    #[test]
    fn a_bot_that_was_never_installed_from_a_package_exports() {
        let mut lone = bot("b1", "Helper");
        lone.uses = vec!["github".to_owned()];
        lone.tools_off = vec!["Bash".to_owned()];
        lone.skills = vec![skill("deep-research", "Search well")];
        lone.avatar = Some(Ok((png(), "rounded")));
        lone.picture_url = Some("/api/attachments/a.png".to_owned());
        let draft = export(
            Input {
                bots: vec![lone],
                ..Default::default()
            },
            "draft-1".to_owned(),
            privacy(),
        )
        .unwrap();
        assert_eq!(draft.slug, "helper");
        assert_eq!(draft.scope, "bot");
        assert_eq!(
            draft.card["counts"],
            json!({ "bots": 1, "skills": 1, "routines": 0, "apps": 1 })
        );
        assert_eq!(
            draft.card["avatars"][0]["picture"],
            json!("/api/attachments/a.png")
        );
        assert_eq!(draft.card["tagline"], json!("Lead"));
        let paths: Vec<&str> = draft.files.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(
            paths,
            ["avatars/helper.png", "skills/deep-research/SKILL.md"]
        );
        assert!(draft.markdown.contains("Skills: deep-research"));
        assert!(draft.markdown.contains("\"avatarCrop\":\"rounded\""));
        assert!(draft.markdown.contains("\"tools\":{\"off\":[\"Bash\"]}"));
        assert_eq!(draft.details["apps"][0]["label"], json!("Github"));
    }

    #[test]
    fn a_department_carries_rooms_routines_brief_and_the_chief() {
        let mut chief = bot("b1", "Chief");
        chief.chief = true;
        chief.installed = installed("crew", "chief", vec![app("mail", Some(true))]);
        let mut worker = bot("b2", "Worker");
        worker.installed = installed("crew", "worker", vec![app("mail", None)]);
        worker.skills = vec![skill("notes", "Take notes")];
        let draft = export(
            Input {
                section: Some("Crew".to_owned()),
                bots: vec![chief, worker],
                rooms: vec![
                    RoomIn {
                        id: "r1".to_owned(),
                        name: "War room".to_owned(),
                        members: vec!["b1".to_owned(), "b2".to_owned(), "gone".to_owned()],
                        bulletin: "Be quick".to_owned(),
                        responder: Responder::Auto(Some("b2".to_owned())),
                    },
                    RoomIn {
                        id: "r2".to_owned(),
                        name: "Empty".to_owned(),
                        members: vec!["gone".to_owned()],
                        ..Default::default()
                    },
                ],
                routines: vec![
                    RoutineIn {
                        id: "t1".to_owned(),
                        name: "Morning".to_owned(),
                        bot_id: "b2".to_owned(),
                        prompt: "Summarise\nthe night".to_owned(),
                        run_on: json!("maus"),
                        schedule: json!({ "type": "daily", "time": "08:00", "weekdays": [1, 2] }),
                        duration_minutes: json!(30),
                        has_attachments: true,
                        ..Default::default()
                    },
                    RoutineIn {
                        id: "t2".to_owned(),
                        name: "Goal".to_owned(),
                        bot_id: "b2".to_owned(),
                        target: Target::Goal,
                        group_id: Some("r1".to_owned()),
                        prompt: "Plan".to_owned(),
                        run_on: json!("maus"),
                        schedule: json!({ "type": "once", "at": 9 }),
                        duration_minutes: json!(10),
                        ..Default::default()
                    },
                    RoutineIn {
                        id: "t3".to_owned(),
                        name: "Event".to_owned(),
                        bot_id: "b2".to_owned(),
                        schedule: json!({ "type": "event" }),
                        ..Default::default()
                    },
                    RoutineIn {
                        id: "t4".to_owned(),
                        name: "Message".to_owned(),
                        bot_id: "b2".to_owned(),
                        target: Target::Message,
                        schedule: json!({ "type": "once", "at": 1 }),
                        ..Default::default()
                    },
                ],
                brief: Some("  Ship it  ".to_owned()),
                ..Default::default()
            },
            "draft-2".to_owned(),
            privacy(),
        )
        .unwrap();
        assert_eq!(draft.slug, "crew");
        assert_eq!(draft.scope, "department");
        assert_eq!(draft.manifest_name(), "team.md");
        assert_eq!(
            draft.card["counts"],
            json!({ "bots": 2, "skills": 1, "routines": 2, "apps": 1 })
        );
        assert_eq!(
            draft.card["skipped"],
            json!(["files attached to a routine (routines[morning].attachments)"])
        );
        assert_eq!(draft.details["brief"], json!("Ship it"));
        assert_eq!(draft.details["groupChats"].as_array().unwrap().len(), 1);
        assert!(draft.markdown.contains("\"leader\":\"chief\""));
        assert!(
            draft
                .markdown
                .contains("\"defaultResponder\":{\"kind\":\"agent\",\"agent\":\"worker\"}")
        );
        assert!(draft.markdown.contains("\"enabledAfterInstall\":false"));
        assert!(draft.markdown.contains("## Chief of Staff\n\nChief\n"));
        assert!(
            draft
                .markdown
                .contains("- Morning (paused until you turn it on): Summarise\n")
        );
        assert!(draft.markdown.contains("### Department brief\n\nShip it"));
    }

    #[test]
    fn skills_that_clash_or_overflow_are_left_out_with_a_reason() {
        let mut first = bot("b1", "One");
        first.skills = vec![skill("same", "A"), skill("fine", "F")];
        let mut second = bot("b2", "Two");
        second.skills = vec![skill("same", "B"), skill("fine", "F")];
        let mut crowded = bot("b3", "Three");
        crowded.skills = (0..32).map(|n| skill(&format!("s{n:02}"), "x")).collect();
        let draft = export(
            Input {
                section: Some("Crew".to_owned()),
                bots: vec![first, second, crowded],
                ..Default::default()
            },
            "draft-3".to_owned(),
            privacy(),
        )
        .unwrap();
        let skipped = draft.card["skipped"].as_array().unwrap();
        assert!(skipped.contains(&json!(
            "a skill two bots have in different versions (skills[same])"
        )));
        assert!(skipped.contains(&json!(
            "skills past a bot's limit (agents[three].skills[s30])"
        )));
        assert!(skipped.contains(&json!(
            "skills past a bot's limit (agents[three].skills[s31])"
        )));
        assert_eq!(draft.card["counts"]["skills"], json!(31));
    }

    #[test]
    fn bad_pictures_become_skips_and_credentials_set_the_flag() {
        let mut lone = bot("b1", "Helper");
        lone.avatar = Some(Err("picture_too_large"));
        lone.soul = "Use key sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH".to_owned();
        let draft = export(
            Input {
                bots: vec![lone],
                ..Default::default()
            },
            "draft-4".to_owned(),
            privacy(),
        )
        .unwrap();
        assert_eq!(
            draft.card["skipped"],
            json!(["a picture over 64 KB (agents[helper].appearance.avatar)"])
        );
        assert_eq!(draft.card["secret"], json!(true));
        assert!(
            !draft
                .markdown
                .contains("abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH")
        );
        assert!(draft.files.is_empty());
    }

    #[test]
    fn an_empty_department_and_unstable_keys_are_refused() {
        let nobody = export(
            Input {
                section: Some("Crew".to_owned()),
                ..Default::default()
            },
            "d".to_owned(),
            privacy(),
        );
        assert!(matches!(nobody, Err(PreviewError::Refused(_))));
        let mut huge = bot("b1", "Helper");
        huge.soul = "x".repeat(MAX_MARKDOWN + 1);
        assert!(matches!(
            export(
                Input {
                    bots: vec![huge],
                    ..Default::default()
                },
                "d".to_owned(),
                privacy()
            ),
            Err(PreviewError::TooLarge)
        ));
        let mut many = bot("b1", "Helper");
        many.installed = installed(
            "helper",
            "helper",
            (0..31).map(|n| app(&format!("app{n}"), None)).collect(),
        );
        assert!(matches!(
            export(
                Input {
                    bots: vec![many],
                    ..Default::default()
                },
                "d".to_owned(),
                privacy()
            ),
            Err(PreviewError::Invalid)
        ));
    }

    #[test]
    fn duplicate_apps_prefer_the_required_copy() {
        let mut lone = bot("b1", "Helper");
        lone.installed = installed(
            "helper",
            "helper",
            vec![
                app("mail", Some(true)),
                app("mail", Some(false)),
                app("chat", None),
            ],
        );
        let draft = export(
            Input {
                bots: vec![lone],
                ..Default::default()
            },
            "d".to_owned(),
            privacy(),
        )
        .unwrap();
        assert_eq!(draft.details["apps"].as_array().unwrap().len(), 2);
        assert!(draft.markdown.contains("- mail app: Needed"));
    }

    fn entries(zip: &[u8]) -> Vec<(String, Vec<u8>)> {
        let end = &zip[zip.len() - 22..];
        assert_eq!(&end[..4], b"PK\x05\x06");
        let count = u16::from_le_bytes([end[10], end[11]]) as usize;
        let mut at = u32::from_le_bytes(end[16..20].try_into().unwrap()) as usize;
        let mut out = Vec::new();
        for _ in 0..count {
            assert_eq!(&zip[at..at + 4], b"PK\x01\x02");
            let crc = u32::from_le_bytes(zip[at + 16..at + 20].try_into().unwrap());
            let size = u32::from_le_bytes(zip[at + 24..at + 28].try_into().unwrap()) as usize;
            let name_length = u16::from_le_bytes([zip[at + 28], zip[at + 29]]) as usize;
            let offset = u32::from_le_bytes(zip[at + 42..at + 46].try_into().unwrap()) as usize;
            let name = String::from_utf8(zip[at + 46..at + 46 + name_length].to_vec()).unwrap();
            assert_eq!(&zip[offset..offset + 4], b"PK\x03\x04");
            let start = offset + 30 + name_length;
            let data = zip[start..start + size].to_vec();
            assert_eq!(crc32(&data), crc);
            out.push((name, data));
            at += 46 + name_length;
        }
        out
    }

    #[test]
    fn the_zip_holds_every_file_with_the_manifest_last() {
        let mut lone = bot("b1", "Helper");
        lone.skills = vec![SkillIn {
            files: vec![("scripts/run.sh".to_owned(), "echo hi\n".to_owned())],
            ..skill("shell", "Run it")
        }];
        lone.avatar = Some(Ok((png(), "circle")));
        let draft = export(
            Input {
                bots: vec![lone],
                ..Default::default()
            },
            "d".to_owned(),
            privacy(),
        )
        .unwrap();
        let listed = entries(&draft.zip());
        let names: Vec<&str> = listed.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            [
                "helper/avatars/helper.png",
                "helper/skills/shell/SKILL.md",
                "helper/skills/shell/scripts/run.sh",
                "helper/bot.md",
            ]
        );
        assert_eq!(listed[3].1, draft.markdown.as_bytes());
        assert_eq!(listed[2].1, b"echo hi\n");
        assert_eq!(Draft::new_id().len(), 16);
    }

    #[test]
    fn a_stored_folder_must_still_read_as_its_own_template() {
        let draft = export(
            Input {
                bots: vec![bot("b1", "Helper")],
                ..Default::default()
            },
            "d".to_owned(),
            privacy(),
        )
        .unwrap();
        let stamp = json!({ "redacted": 0 });
        assert!(
            Draft::reopen(
                "d".into(),
                "helper".into(),
                draft.markdown.clone(),
                stamp.clone()
            )
            .is_ok()
        );
        assert!(
            Draft::reopen(
                "d".into(),
                "other".into(),
                draft.markdown.clone(),
                stamp.clone()
            )
            .is_err()
        );
        assert!(
            Draft::reopen("d".into(), "helper".into(), "# nope".into(), stamp.clone()).is_err()
        );
        let missing = draft
            .markdown
            .replace("\"agents\":[", "\"skills\":[\"ghost\"],\"agents\":[");
        assert!(Draft::reopen("d".into(), "helper".into(), missing, stamp).is_err());
    }
}
