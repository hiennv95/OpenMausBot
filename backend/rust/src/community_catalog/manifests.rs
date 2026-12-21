use super::{invalid, key, present, read_regular_file, text, trim};
use axum::body::Bytes;
use rustix::fs::{Mode, OFlags, open, openat};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json, value::RawValue};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const FORMAT: &str = "openmaus.team";
const FILE_LIMIT: usize = 1_000_000;
const MEMBER_LIMIT: usize = 200;
const PREVIEW_SLOTS: usize = 2;

pub(super) struct Library {
    root: Arc<File>,
    entries: HashMap<String, Option<PathBuf>>,
    slots: Arc<Semaphore>,
}

pub(crate) enum PreviewError {
    UnknownTeam,
    Unavailable,
    Busy,
}

struct PreviewBody {
    bytes: Vec<u8>,
    _slot: OwnedSemaphorePermit,
}

impl AsRef<[u8]> for PreviewBody {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl Library {
    pub(super) fn open(catalog: &Path, teams: &[Value]) -> io::Result<Self> {
        let directory = catalog
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let root = open(
            directory,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let entries = teams
            .iter()
            .map(|team| {
                let slug = team["slug"].as_str().expect("catalog normalizes the slug");
                let path = if team.get("folder").is_none() && team.get("package").is_none() {
                    Some(PathBuf::from(
                        team["manifest"]
                            .as_str()
                            .expect("catalog validates the manifest path"),
                    ))
                } else {
                    None
                };
                (slug.to_owned(), path)
            })
            .collect();
        Ok(Self {
            root: Arc::new(root.into()),
            entries,
            slots: Arc::new(Semaphore::new(PREVIEW_SLOTS)),
        })
    }

    pub(super) async fn preview(&self, slug: &str) -> Result<Bytes, PreviewError> {
        let path = self
            .entries
            .get(slug)
            .ok_or(PreviewError::UnknownTeam)?
            .as_ref()
            .ok_or(PreviewError::Unavailable)?
            .clone();
        let slot = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| PreviewError::Busy)?;
        let root = Arc::clone(&self.root);
        tokio::task::spawn_blocking(move || {
            let file = open_relative(&root, &path)?;
            let manifest = parse_manifest(&read_regular_file(file, FILE_LIMIT)?)?;
            let bytes = serde_json::to_vec(&manifest).map_err(io::Error::other)?;
            Ok::<_, io::Error>(Bytes::from_owner(PreviewBody { bytes, _slot: slot }))
        })
        .await
        .map_err(|_| PreviewError::Unavailable)?
        .map_err(|_| PreviewError::Unavailable)
    }
}

fn open_relative(root: &File, path: &Path) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let mut directories = path.components().peekable();
    let mut current = None;
    while let Some(std::path::Component::Normal(component)) = directories.next() {
        let at = current.as_ref().map_or_else(|| root.as_fd(), AsFd::as_fd);
        if directories.peek().is_none() {
            return Ok(openat(at, component, flags, Mode::empty())?.into());
        }
        current = Some(openat(
            at,
            component,
            flags | OFlags::DIRECTORY,
            Mode::empty(),
        )?);
    }
    Err(invalid("invalid manifest path"))
}

#[derive(Deserialize)]
struct Manifest<'a> {
    format: String,
    version: f64,
    #[serde(borrow)]
    team: Team<'a>,
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "'de: 'a"))]
struct Team<'a> {
    name: String,
    description: Option<String>,
    members: Vec<Member>,
    room: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Member {
    key: String,
    name: String,
    title: Option<String>,
    description: Option<String>,
    #[serde(default, deserialize_with = "present_string")]
    soul: Option<String>,
    appearance: Appearance,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Color {
    Green,
    Blue,
    Red,
    Orange,
    Purple,
    Cyan,
    Pink,
    Yellow,
    Teal,
    Coral,
    Silver,
    Chrome,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Appearance {
    color: Color,
    mascot_expression: Option<String>,
    mascot_body: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Room<'a> {
    name: String,
    bulletin: Option<String>,
    #[serde(borrow)]
    default_responder: Responder<'a>,
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "'de: 'a"))]
struct Responder<'a> {
    kind: String,
    #[serde(default, deserialize_with = "present")]
    member: Option<&'a RawValue>,
}

pub(crate) fn parse_manifest(bytes: &[u8]) -> io::Result<Value> {
    omb_backend::json_input::check(bytes).map_err(io::Error::other)?;
    let manifest: Manifest<'_> = serde_json::from_slice(bytes).map_err(io::Error::other)?;
    if manifest.format != FORMAT || !matches!(manifest.version, 1.0 | 2.0) {
        return Err(invalid("unsupported team manifest"));
    }
    let Team {
        name,
        description,
        members,
        room,
    } = manifest.team;
    if !(1..=MEMBER_LIMIT).contains(&members.len()) {
        return Err(invalid("invalid team size"));
    }
    let mut keys = HashSet::with_capacity(members.len());
    let members = members
        .iter()
        .map(|member| {
            let id = trim(&member.key);
            if !key(id, 64, true) || !keys.insert(id) {
                return Err(invalid("invalid or repeated member key"));
            }
            member.wire(id)
        })
        .collect::<io::Result<Vec<_>>>()?;
    let mut team = json!({ "name": text(&name, 100)? });
    team["members"] = Value::Array(members);
    if let Some(description) = optional_text(description.as_deref(), 2_000)? {
        team["description"] = json!(description);
    }
    if manifest.version == 1.0 {
        let room = room.ok_or_else(|| invalid("legacy team must include a room"))?;
        let room: Room<'_> = serde_json::from_str(room.get()).map_err(io::Error::other)?;
        team["room"] = json!({
            "name": text(&room.name, 100)?,
            "bulletin": optional_text(room.bulletin.as_deref(), 12_000)?.unwrap_or_default(),
            "defaultResponder": responder(&room.default_responder, &keys)?,
        });
    }
    let mut wire = json!({ "format": FORMAT, "version": manifest.version as u8 });
    wire["team"] = team;
    Ok(wire)
}

pub(crate) fn legacy_share_details(bytes: &[u8]) -> io::Result<Value> {
    let manifest = parse_manifest(bytes)?;
    let team = &manifest["team"];
    let description = team["description"].as_str().unwrap_or_default();
    let members = team["members"].as_array().expect("validated team members");
    let bots: Vec<_> = members.iter().map(|member| {
        let mut bot = json!({
            "key": member["key"], "name": member["name"], "color": member["appearance"]["color"],
            "skills": [],
        });
        for field in ["title", "description"] {
            if member[field].as_str().is_some_and(|value| !value.is_empty()) {
                bot[field] = member[field].clone();
            }
        }
        bot
    }).collect();
    let mut details = json!({
        "scope": "department", "name": team["name"], "tagline": description,
        "bots": bots, "skills": [], "routines": [], "apps": [], "groupChats": [],
    });
    if !description.is_empty() {
        details["summary"] = json!(description);
    }
    Ok(json!({ "details": details }))
}

impl Member {
    fn wire(&self, id: &str) -> io::Result<Value> {
        let mut appearance = json!({ "color": self.appearance.color });
        for (field, value, limit) in [
            (
                "mascotExpression",
                self.appearance.mascot_expression.as_deref(),
                80,
            ),
            ("mascotBody", self.appearance.mascot_body.as_deref(), 40),
        ] {
            if let Some(value) = optional_text(value, limit)? {
                appearance[field] = json!(value);
            }
        }
        let mut wire = json!({
            "key": id, "name": text(&self.name, 100)?,
            "title": optional_text(self.title.as_deref(), 200)?.unwrap_or_default(),
            "description": optional_text(self.description.as_deref(), 4_000)?.unwrap_or_default(),
            "appearance": appearance,
        });
        if let Some(soul) = &self.soul {
            if soul.len() > 24_000 {
                return Err(invalid("standing instructions exceed 24,000 bytes"));
            }
            wire["soul"] = json!(soul);
        }
        Ok(wire)
    }
}

fn responder(value: &Responder<'_>, keys: &HashSet<&str>) -> io::Result<Value> {
    let mut kind = value.kind.as_str();
    if !matches!(kind, "member" | "everyone" | "mentions" | "auto") {
        kind = "mentions";
    }
    let mut wire = json!({ "kind": kind });
    if kind == "member" || (kind == "auto" && value.member.is_some()) {
        let name = value
            .member
            .ok_or_else(|| invalid("missing responder member"))?;
        let name: String = serde_json::from_str(name.get()).map_err(io::Error::other)?;
        let member = text(&name, 64)?;
        if !keys.contains(member) {
            return Err(invalid("responder is not a team member"));
        }
        wire["member"] = json!(member);
    }
    Ok(wire)
}

fn optional_text(value: Option<&str>, limit: usize) -> io::Result<Option<&str>> {
    value
        .map(trim)
        .filter(|s| !s.is_empty())
        .map(|s| text(s, limit))
        .transpose()
}

fn present_string<'de, D: Deserializer<'de>>(value: D) -> Result<Option<String>, D::Error> {
    String::deserialize(value).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn retained_http_payloads_count_toward_the_preview_limit() {
        let directory = tempfile::tempdir().unwrap();
        let relative = "teams/demo/team.mausteam.json";
        let manifest = directory.path().join(relative);
        std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        std::fs::write(&manifest, br#"{"format":"openmaus.team","version":2,"team":{"name":"Demo","members":[{"key":"one","name":"One","appearance":{"color":"blue"}}]}}"#).unwrap();
        let catalog = directory.path().join("catalog.json");
        let library =
            Library::open(&catalog, &[json!({ "slug": "demo", "manifest": relative })]).unwrap();
        let first = library.preview("demo").await.ok().unwrap();
        let second = library.preview("demo").await.ok().unwrap();
        let queued = first.slice(..8);
        drop(first);
        assert!(matches!(
            library.preview("demo").await,
            Err(PreviewError::Busy)
        ));
        drop(queued);
        assert!(library.preview("demo").await.is_ok());
        drop(second);
    }

    fn manifest(version: u8, team: Value) -> Vec<u8> {
        serde_json::to_vec(&json!({ "format": "openmaus.team", "version": version, "team": team }))
            .unwrap()
    }

    fn member(key: &str) -> Value {
        json!({
            "key": key, "name": "One", "title": "Lead", "description": "Does things",
            "soul": "Be kind",
            "appearance": { "color": "blue", "mascotExpression": "happy", "mascotBody": "cat" },
        })
    }

    #[test]
    fn v2_manifest_wires_members_and_details() {
        let bytes = manifest(
            2,
            json!({ "name": "Demo", "description": "Crew", "members": [member("one")] }),
        );
        let parsed = parse_manifest(&bytes).unwrap();
        assert_eq!(parsed["version"], json!(2));
        assert_eq!(parsed["team"]["description"], json!("Crew"));
        let one = &parsed["team"]["members"][0];
        assert_eq!(one["soul"], json!("Be kind"));
        assert_eq!(one["appearance"]["mascotExpression"], json!("happy"));
        assert_eq!(one["appearance"]["mascotBody"], json!("cat"));

        let details = legacy_share_details(&bytes).unwrap();
        let details = &details["details"];
        assert_eq!(details["summary"], json!("Crew"));
        assert_eq!(details["bots"][0]["color"], json!("blue"));
        assert_eq!(details["bots"][0]["title"], json!("Lead"));
    }

    #[test]
    fn v1_manifest_requires_and_wires_a_room() {
        for (responder, expected) in [
            (
                json!({ "kind": "member", "member": "one" }),
                json!({ "kind": "member", "member": "one" }),
            ),
            (json!({ "kind": "everyone" }), json!({ "kind": "everyone" })),
            (json!({ "kind": "strange" }), json!({ "kind": "mentions" })),
        ] {
            let bytes = manifest(
                1,
                json!({
                    "name": "Demo", "members": [member("one")],
                    "room": { "name": "War", "bulletin": "B", "defaultResponder": responder },
                }),
            );
            let parsed = parse_manifest(&bytes).unwrap();
            assert_eq!(parsed["team"]["room"]["defaultResponder"], expected);
            assert_eq!(parsed["team"]["room"]["name"], json!("War"));
        }

        let no_room = manifest(1, json!({ "name": "Demo", "members": [member("one")] }));
        assert!(parse_manifest(&no_room).is_err());

        let ghost = manifest(
            1,
            json!({
                "name": "Demo", "members": [member("one")],
                "room": { "name": "War", "defaultResponder": { "kind": "member", "member": "ghost" } },
            }),
        );
        assert!(parse_manifest(&ghost).is_err());

        let missing = manifest(
            1,
            json!({
                "name": "Demo", "members": [member("one")],
                "room": { "name": "War", "defaultResponder": { "kind": "member" } },
            }),
        );
        assert!(parse_manifest(&missing).is_err());
    }

    #[test]
    fn manifest_guards_reject_bad_teams() {
        let team = json!({ "name": "Demo", "members": [member("one")] });
        for bytes in [
            manifest(3, team.clone()),
            serde_json::to_vec(&json!({ "format": "other", "version": 2, "team": team.clone() }))
                .unwrap(),
            manifest(2, json!({ "name": "Demo", "members": [] })),
            manifest(
                2,
                json!({ "name": "Demo", "members": [member("one"), member("one")] }),
            ),
            manifest(2, json!({ "name": "Demo", "members": [member("Bad Key")] })),
            b"not json".to_vec(),
        ] {
            assert!(parse_manifest(&bytes).is_err());
        }

        let mut soulful = member("one");
        soulful["soul"] = json!("x".repeat(24_001));
        let bytes = manifest(2, json!({ "name": "Demo", "members": [soulful] }));
        assert!(parse_manifest(&bytes).is_err());
    }

    #[tokio::test]
    async fn preview_refuses_unknown_unavailable_and_symlinked_teams() {
        let directory = tempfile::tempdir().unwrap();
        let catalog = directory.path().join("catalog.json");
        let library = Library::open(
            &catalog,
            &[
                json!({ "slug": "demo", "manifest": "teams/demo/team.mausteam.json" }),
                json!({ "slug": "packed", "manifest": "x", "folder": "teams/packed" }),
            ],
        )
        .unwrap();
        assert!(matches!(
            library.preview("ghost").await,
            Err(PreviewError::UnknownTeam)
        ));
        assert!(matches!(
            library.preview("packed").await,
            Err(PreviewError::Unavailable)
        ));
        assert!(matches!(
            library.preview("demo").await,
            Err(PreviewError::Unavailable)
        ));

        let root = directory.path().join("teams/demo");
        std::fs::create_dir_all(&root).unwrap();
        let outside = directory.path().join("outside.json");
        std::fs::write(
            &outside,
            manifest(2, json!({ "name": "D", "members": [member("one")] })),
        )
        .unwrap();
        std::os::unix::fs::symlink(&outside, root.join("team.mausteam.json")).unwrap();
        assert!(matches!(
            library.preview("demo").await,
            Err(PreviewError::Unavailable)
        ));
    }
}
