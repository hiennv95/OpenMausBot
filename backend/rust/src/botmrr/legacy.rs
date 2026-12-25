use super::{Assets, Manifest, PreviewError, key, load_skill, text};
use serde::Deserialize;
use serde_json::{Map, Value, value::RawValue};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};

pub(super) const MARKDOWN_LIMIT: usize = 1_000_000;

#[derive(Deserialize)]
struct V1Package {
    #[serde(flatten)]
    manifest: Manifest,
    id: String,
    release: String,
    category: String,
    author: Author,
    license: String,
    outcomes: Vec<String>,
    #[serde(rename = "setupMinutes")]
    setup_minutes: u16,
    #[serde(rename = "chiefOfStaff")]
    leader: Option<String>,
    skills: Option<Skills>,
}

#[derive(Deserialize)]
struct Author {
    name: String,
}

#[derive(Deserialize)]
struct Skills {
    version: u8,
    entries: Vec<Skill>,
}

#[derive(Deserialize)]
struct Skill {
    name: String,
    description: String,
    instructions: String,
    #[serde(default)]
    files: Vec<Sidecar>,
}

#[derive(Deserialize)]
struct Sidecar {
    path: String,
    content: String,
}

#[derive(Deserialize)]
struct JsonEnvelope<'a> {
    format: &'a str,
    version: f64,
    #[serde(borrow)]
    package: Option<&'a RawValue>,
}

pub(super) fn preview_json(content: &str) -> Result<Value, PreviewError> {
    omb_backend::json_input::check(content.as_bytes()).map_err(|_| PreviewError::Invalid)?;
    let envelope: JsonEnvelope =
        serde_json::from_str(content).map_err(|_| PreviewError::Invalid)?;
    match (envelope.format, envelope.version) {
        ("openmaus.package", 1.0) => {
            let package = envelope.package.ok_or(PreviewError::Invalid)?;
            let definition =
                serde_json::from_str(package.get()).map_err(|_| PreviewError::Invalid)?;
            preview_v1("department", definition)
        }
        #[cfg(unix)]
        ("openmaus.team", 1.0 | 2.0) => {
            crate::community_catalog::legacy_share_details(content.as_bytes())
                .map_err(|_| PreviewError::Invalid)
        }
        #[cfg(unix)]
        ("openmaus.package", 2.0 | 3.0) => {
            let package = envelope.package.ok_or(PreviewError::Invalid)?;
            let definition =
                serde_json::from_str(package.get()).map_err(|_| PreviewError::Invalid)?;
            super::preview_package(definition)
        }
        ("openmaus.package", version) if version.fract() == 0.0 && version > 3.0 => {
            Err(PreviewError::Refused(super::NEWER_PACKAGE.into()))
        }
        ("openmaus.package", _) => Err(PreviewError::Refused(super::UNSUPPORTED_VERSION.into())),
        _ => Err(PreviewError::Invalid),
    }
}

pub(super) fn preview_markdown(
    scope: &str,
    content: &str,
    mut metadata: Map<String, Value>,
) -> Result<Value, PreviewError> {
    if content.len() > MARKDOWN_LIMIT {
        return Err(PreviewError::TooLarge);
    }
    if metadata.remove("botmrr").and_then(|value| value.as_f64()) != Some(1.0) {
        return Err(PreviewError::Refused(
            "BotMRR Markdown version is not supported".into(),
        ));
    }
    for heading in [
        "Activation",
        "Mission",
        "Outcomes",
        "Connections",
        "Team",
        "Chief of Staff",
        "Completion rule",
    ] {
        if !content.contains(&format!("## {heading}")) {
            return Err(PreviewError::Refused(
                format!("This Markdown is missing its {heading} section").into(),
            ));
        }
    }
    let definition =
        serde_json::from_value(Value::Object(metadata)).map_err(|_| PreviewError::Invalid)?;
    preview_v1(scope, definition)
}

fn preview_v1(scope: &str, package: V1Package) -> Result<Value, PreviewError> {
    let release: Vec<_> = text(&package.release, 30)?.split('.').collect();
    if !key(text(&package.id, 80)?, false)
        || release.len() != 3
        || release
            .iter()
            .any(|part| part.is_empty() || !part.bytes().all(|ch| ch.is_ascii_digit()))
        || !(1..=12).contains(&package.outcomes.len())
        || !(1..=240).contains(&package.setup_minutes)
    {
        return Err(PreviewError::Invalid);
    }
    text(&package.category, 80)?;
    text(&package.author.name, 100)?;
    text(&package.license, 80)?;
    for outcome in &package.outcomes {
        text(outcome, 240)?;
    }
    let V1Package {
        mut manifest,
        leader,
        skills,
        ..
    } = package;
    let capabilities = manifest
        .requirements
        .capabilities
        .as_deref()
        .ok_or(PreviewError::Invalid)?;
    if capabilities.len() > 20 {
        return Err(PreviewError::Invalid);
    }
    for capability in capabilities {
        text(capability, 80)?;
    }
    if manifest.team.is_some()
        || manifest.agents.is_empty()
        || !manifest.connections.is_empty()
        || manifest
            .agents
            .iter()
            .any(|agent| agent.skills.len() > 20 || agent.appearance.avatar.is_some())
    {
        return Err(PreviewError::Invalid);
    }
    manifest.team = Some(super::Team {
        leader,
        brief: None,
    });
    let referenced: HashSet<_> = manifest
        .agents
        .iter()
        .flat_map(|agent| &agent.skills)
        .collect();
    let mut files = HashMap::new();
    let mut descriptions = Vec::new();
    if let Some(skills) = skills {
        if skills.version != 1 || !(1..=20).contains(&skills.entries.len()) {
            return Err(PreviewError::Invalid);
        }
        for skill in skills.entries {
            if skill.name.len() > 64
                || !key(&skill.name, false)
                || !referenced.contains(&skill.name)
                || files
                    .insert(
                        format!("skills/{}/SKILL.md", skill.name),
                        skill.instructions,
                    )
                    .is_some()
            {
                return Err(PreviewError::Invalid);
            }
            let mut paths = Vec::new();
            for sidecar in skill.files {
                files.insert(
                    format!("skills/{}/{}", skill.name, sidecar.path),
                    sidecar.content,
                );
                paths.push(sidecar.path);
            }
            manifest.skill_files.insert(skill.name.clone(), paths);
            manifest.skills.push(skill.name.clone());
            descriptions.push((skill.name, skill.description));
        }
    }
    let mut assets = Assets {
        read: |path: &str, _: usize| {
            files
                .get(path)
                .map(|content| Cow::Borrowed(content.as_str()))
                .ok_or(PreviewError::Invalid)
        },
        used: HashMap::new(),
        bytes: 0,
        expanded_pictures: 0,
    };
    // Package v1 requires the inline description to agree with SKILL.md.
    for (name, description) in descriptions {
        if load_skill(&name, manifest.skill_files.get(&name), &mut assets)? != description.trim() {
            return Err(PreviewError::Invalid);
        }
    }
    manifest.details(scope, &mut assets)
}
