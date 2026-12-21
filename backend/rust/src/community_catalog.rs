use axum::body::Bytes;
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::LazyLock;

const FORMAT: &str = "openmaus.catalog";
const REPOSITORY: &str = "https://github.com/milind-soni/openmausbot-teams";
const MAX_BYTES: usize = 2_000_000;
const MAX_TEAMS: usize = 1000;
const MAX_FACES: usize = 50;
const MAX_PICTURE_BYTES: usize = 64 * 1024;

pub(super) struct Catalog {
    body: Bytes,
    #[cfg(unix)]
    manifests: manifests::Library,
}

#[cfg(all(feature = "contract-fixture", unix))]
pub(super) use manifests::parse_manifest as parse_team_manifest;
#[cfg(unix)]
pub(super) use manifests::{PreviewError, legacy_share_details};

#[derive(Deserialize)]
struct Index<'a> {
    format: String,
    version: f64,
    #[serde(borrow)]
    teams: Vec<Entry<'a>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", bound(deserialize = "'de: 'a"))]
struct Entry<'a> {
    slug: String,
    name: String,
    summary: String,
    category: String,
    manifest: String,
    readme: String,
    skills: Vec<String>,
    members: f64,
    outcome: Option<&'a RawValue>,
    setup_minutes: Option<&'a RawValue>,
    featured: Option<&'a RawValue>,
    #[serde(default, deserialize_with = "present")]
    package: Option<&'a RawValue>,
    folder: Option<&'a RawValue>,
    kind: Option<&'a RawValue>,
    avatars: Option<&'a RawValue>,
    requires: Option<&'a RawValue>,
    author: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Requires {
    apps: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Author {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", bound(deserialize = "'de: 'a"))]
struct Face<'a> {
    key: String,
    name: String,
    color: String,
    mascot_body: Option<&'a RawValue>,
    mascot_expression: Option<&'a RawValue>,
    picture: Option<&'a RawValue>,
}

impl Catalog {
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        let contents = read_regular_file(open_catalog(path)?, MAX_BYTES)?;
        omb_backend::json_input::check(&contents).map_err(io::Error::other)?;
        let index: Index<'_> = serde_json::from_slice(&contents).map_err(io::Error::other)?;
        if index.format != FORMAT || index.version != 1.0 || index.teams.len() > MAX_TEAMS {
            return Err(invalid(
                "unsupported catalog format, version, or team count",
            ));
        }
        let mut slugs = HashSet::with_capacity(index.teams.len());
        let teams = index
            .teams
            .into_iter()
            .enumerate()
            .map(|(i, entry)| {
                let slug = trim(&entry.slug);
                if !key(slug, 80, false) || !slugs.insert(slug.to_owned()) {
                    return Err(invalid(format!("invalid or repeated slug at teams[{i}]")));
                }
                entry
                    .wire()
                    .map_err(|error| invalid(format!("teams[{i}]: {error}")))
            })
            .collect::<io::Result<Vec<_>>>()?;
        #[cfg(unix)]
        let manifests = manifests::Library::open(path, &teams)?;
        let mut wire = json!({ "format": FORMAT, "version": 1, "repositoryUrl": REPOSITORY });
        wire["teams"] = Value::Array(teams);
        Ok(Self {
            body: serde_json::to_vec(&wire).map_err(io::Error::other)?.into(),
            #[cfg(unix)]
            manifests,
        })
    }

    pub(super) fn body(&self) -> Bytes {
        self.body.clone()
    }

    #[cfg(unix)]
    pub(super) async fn preview(&self, slug: &str) -> Result<Bytes, PreviewError> {
        self.manifests.preview(slug).await
    }
}

fn read_regular_file(file: File, limit: usize) -> io::Result<Vec<u8>> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(invalid("expected a regular file"));
    }
    let oversized = || invalid(format!("community file exceeds {limit} bytes"));
    if metadata.len() > limit as u64 {
        return Err(oversized());
    }
    let mut contents = Vec::with_capacity(metadata.len() as usize + 1);
    file.take((limit + 1) as u64).read_to_end(&mut contents)?;
    if contents.len() > limit {
        return Err(oversized());
    }
    Ok(contents)
}

#[cfg(unix)]
fn open_catalog(path: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, open};
    Ok(open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?
    .into())
}

#[cfg(not(unix))]
fn open_catalog(path: &Path) -> io::Result<File> {
    if !path.metadata()?.is_file() {
        return Err(invalid("catalog must be a regular file"));
    }
    File::open(path)
}

impl Entry<'_> {
    fn wire(self) -> io::Result<Value> {
        let slug = trim(&self.slug);
        let prefix = format!("teams/{slug}/");
        let skills_prefix = format!("{prefix}skills/");
        let apps = self
            .requires
            .filter(|raw| raw.get().starts_with('{'))
            .map(|raw| serde_json::from_str::<Requires>(raw.get()))
            .transpose()
            .map_err(io::Error::other)?
            .and_then(|requires| requires.apps)
            .unwrap_or_default();
        if apps.len() > 30 {
            return Err(invalid("too many required apps"));
        }
        let apps = apps
            .iter()
            .map(|app| text(app, 100))
            .collect::<io::Result<Vec<_>>>()?;
        let skills = self
            .skills
            .iter()
            .map(|skill| path(skill, &skills_prefix, "SKILL.md"))
            .collect::<io::Result<Vec<_>>>()?;
        let mut row = json!({
            "slug": slug, "name": text(&self.name, 100)?, "summary": text(&self.summary, 300)?,
            "category": text(&self.category, 80)?, "manifest": path(&self.manifest, &prefix, ".mausteam.json")?,
            "readme": path(&self.readme, &prefix, "README.md")?,
            "members": count(self.members, 200).ok_or_else(|| invalid("invalid member count"))?,
            "skills": skills, "requires": { "apps": apps },
        });
        if let Some(outcome) = optional::<String>(self.outcome) {
            row["outcome"] = json!(text(&outcome, 300)?);
        }
        if let Some(minutes) = optional::<f64>(self.setup_minutes).and_then(|n| count(n, 240)) {
            row["setupMinutes"] = json!(minutes);
        }
        if let Some(featured) = optional::<bool>(self.featured) {
            row["featured"] = json!(featured);
        }
        if let Some(package) = self.package {
            let value: String = serde_json::from_str(package.get()).map_err(io::Error::other)?;
            row["package"] = json!(path(&value, "packages/", ".md")?);
        }
        let folder = prefix.trim_end_matches('/');
        if optional::<String>(self.folder).as_deref() == Some(folder) {
            row["folder"] = json!(folder);
        }
        if let Some(kind @ ("bot" | "department")) = optional::<String>(self.kind).as_deref() {
            row["kind"] = json!(kind);
        }
        if let Some(faces) = optional::<Vec<&RawValue>>(self.avatars) {
            row["avatars"] = json!(
                faces
                    .into_iter()
                    .take(MAX_FACES)
                    .filter_map(|raw| serde_json::from_str::<Face<'_>>(raw.get()).ok())
                    .filter_map(Face::wire)
                    .collect::<Vec<_>>()
            );
        }
        if let Some(author) = author(self.author) {
            row["author"] = json!(author);
        }
        Ok(row)
    }
}

impl Face<'_> {
    fn wire(self) -> Option<Value> {
        if !key(&self.key, 64, true) || !key(&self.color, 40, false) {
            return None;
        }
        let mut row =
            json!({ "key": self.key, "name": text(&self.name, 100).ok()?, "color": self.color });
        for (field, value) in [
            ("mascotBody", self.mascot_body),
            ("mascotExpression", self.mascot_expression),
        ] {
            if let Some(value) = optional::<String>(value).filter(|value| key(value, 40, false)) {
                row[field] = json!(value);
            }
        }
        if let Some(picture) = optional::<String>(self.picture).filter(|value| valid_picture(value))
        {
            row["picture"] = json!(picture);
        }
        Some(row)
    }
}

pub(super) fn valid_picture(value: &str) -> bool {
    let Some((mime, data)) = value.split_once(";base64,") else {
        return false;
    };
    if data.len() > MAX_PICTURE_BYTES.div_ceil(3) * 4 {
        return false;
    }
    let Ok(bytes) = STANDARD.decode(data) else {
        return false;
    };
    bytes.len() <= MAX_PICTURE_BYTES
        && match mime {
            "data:image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            "data:image/jpeg" => bytes.starts_with(b"\xff\xd8\xff"),
            "data:image/webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
            _ => false,
        }
}

fn author(raw: Option<&RawValue>) -> Option<String> {
    static CONTROLS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{Cc}\p{Cf}]+").unwrap());
    let name =
        optional::<String>(raw).or_else(|| optional::<Author>(raw).map(|author| author.name))?;
    let name = CONTROLS.replace_all(&name, " ");
    let line = name.split_whitespace().collect::<Vec<_>>().join(" ");
    text(&line, 100).ok()?;
    Some(line)
}

fn optional<'a, T: Deserialize<'a>>(raw: Option<&'a RawValue>) -> Option<T> {
    serde_json::from_str(raw?.get()).ok()
}

fn present<'de, D: serde::Deserializer<'de>>(raw: D) -> Result<Option<&'de RawValue>, D::Error> {
    Deserialize::deserialize(raw).map(Some)
}

fn trim(value: &str) -> &str {
    value.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'))
}

fn text(value: &str, max: usize) -> io::Result<&str> {
    let value = trim(value);
    if value.is_empty() || value.encode_utf16().count() > max {
        return Err(invalid("missing or too long catalog text"));
    }
    Ok(value)
}

fn count(value: f64, max: u16) -> Option<u16> {
    (value >= 1.0 && value <= f64::from(max) && value.fract() == 0.0).then_some(value as u16)
}

fn key(value: &str, max: usize, underscore: bool) -> bool {
    let alnum = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let mut bytes = value.bytes();
    value.len() <= max
        && bytes.next().is_some_and(alnum)
        && bytes.all(|b| alnum(b) || b == b'-' || (underscore && b == b'_'))
}

fn path<'a>(value: &'a str, prefix: &str, suffix: &str) -> io::Result<&'a str> {
    let value = text(value, 300)?;
    if !value.starts_with(prefix)
        || !value.ends_with(suffix)
        || value.contains(['\\', '\0'])
        || value.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(invalid("unsafe catalog path"));
    }
    Ok(value)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
#[cfg(unix)]
mod manifests;

#[cfg(test)]
mod tests {
    use super::*;

    fn team(slug: &str) -> Value {
        json!({
            "slug": slug, "name": "D", "summary": "S", "category": "C",
            "manifest": format!("teams/{slug}/team.mausteam.json"),
            "readme": format!("teams/{slug}/README.md"),
            "skills": [], "members": 1,
        })
    }

    fn catalog_bytes(teams: &[Value]) -> Vec<u8> {
        serde_json::to_vec(&json!({ "format": "openmaus.catalog", "version": 1, "teams": teams }))
            .unwrap()
    }

    fn open_bytes(contents: &[u8]) -> io::Result<Catalog> {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("catalog.json");
        std::fs::write(&path, contents).unwrap();
        Catalog::open(&path)
    }

    #[test]
    fn valid_catalog_opens() {
        let catalog = open_bytes(&catalog_bytes(&[team("demo")])).unwrap();
        let body: Value = serde_json::from_slice(&catalog.body()).unwrap();
        assert_eq!(body["teams"][0]["slug"], json!("demo"));
        assert_eq!(body["repositoryUrl"], json!(REPOSITORY));
    }

    #[test]
    fn malformed_catalogs_fail_without_panicking() {
        let dup = vec![team("demo"), team("demo")];
        let mut many = Vec::new();
        for i in 0..=MAX_TEAMS {
            many.push(team(&format!("t{i:04}")));
        }
        let bad_version = serde_json::to_vec(
            &json!({ "format": "openmaus.catalog", "version": 2, "teams": [team("demo")] }),
        )
        .unwrap();
        for (index, contents) in [
            Vec::new(),
            b"[1,2]".to_vec(),
            b"{}".to_vec(),
            catalog_bytes(&[team("Demo")]),
            catalog_bytes(&dup),
            catalog_bytes(&many),
            bad_version,
            vec![0u8; MAX_BYTES + 1],
        ]
        .into_iter()
        .enumerate()
        {
            assert!(open_bytes(&contents).is_err(), "case {index} opened");
        }
    }

    #[test]
    fn rich_entries_carry_every_optional_field() {
        let png = STANDARD.encode(b"\x89PNG\r\n\x1a\nrest");
        let mut entry = team("demo");
        entry["outcome"] = json!("Ships faster");
        entry["setupMinutes"] = json!(15);
        entry["featured"] = json!(true);
        entry["package"] = json!("packages/demo.md");
        entry["folder"] = json!("teams/demo");
        entry["kind"] = json!("department");
        entry["requires"] = json!({ "apps": ["Mail", "Chat"] });
        entry["author"] = json!({ "name": "  Ada \n Lovelace " });
        entry["skills"] = json!(["teams/demo/skills/deep-research/SKILL.md"]);
        entry["avatars"] = json!([
            { "key": "ada", "name": "Ada", "color": "blue", "mascotBody": "cat", "mascotExpression": "happy", "picture": format!("data:image/png;base64,{png}") },
            { "key": "Bad Key", "name": "Dropped", "color": "blue" },
        ]);
        let catalog = open_bytes(&catalog_bytes(&[entry])).unwrap();
        let body: Value = serde_json::from_slice(&catalog.body()).unwrap();
        let row = &body["teams"][0];
        assert_eq!(row["outcome"], json!("Ships faster"));
        assert_eq!(row["setupMinutes"], json!(15));
        assert_eq!(row["featured"], json!(true));
        assert_eq!(row["package"], json!("packages/demo.md"));
        assert_eq!(row["folder"], json!("teams/demo"));
        assert_eq!(row["kind"], json!("department"));
        assert_eq!(row["requires"], json!({ "apps": ["Mail", "Chat"] }));
        assert_eq!(row["author"], json!("Ada Lovelace"));
        assert_eq!(row["avatars"].as_array().unwrap().len(), 1);
        assert_eq!(row["avatars"][0]["mascotBody"], json!("cat"));
        assert_eq!(
            row["avatars"][0]["picture"],
            json!(format!("data:image/png;base64,{png}"))
        );
    }

    #[test]
    fn invalid_optional_fields_fail_or_drop() {
        let mut many_apps = team("demo");
        many_apps["requires"] =
            json!({ "apps": (0..31).map(|i| format!("app{i}")).collect::<Vec<_>>() });
        assert!(open_bytes(&catalog_bytes(&[many_apps])).is_err());

        let mut bad_members = team("demo");
        bad_members["members"] = json!(0);
        assert!(open_bytes(&catalog_bytes(&[bad_members])).is_err());

        let mut fractional = team("demo");
        fractional["members"] = json!(1.5);
        assert!(open_bytes(&catalog_bytes(&[fractional])).is_err());

        let mut unsafe_path = team("demo");
        unsafe_path["manifest"] = json!("teams/demo/../team.mausteam.json");
        assert!(open_bytes(&catalog_bytes(&[unsafe_path])).is_err());

        let mut long_name = team("demo");
        long_name["name"] = json!("x".repeat(101));
        assert!(open_bytes(&catalog_bytes(&[long_name])).is_err());

        let mut bad_kind = team("demo");
        bad_kind["kind"] = json!("org");
        bad_kind["setupMinutes"] = json!(999);
        let catalog = open_bytes(&catalog_bytes(&[bad_kind])).unwrap();
        let body: Value = serde_json::from_slice(&catalog.body()).unwrap();
        assert!(body["teams"][0].get("kind").is_none());
        assert!(body["teams"][0].get("setupMinutes").is_none());
    }

    #[test]
    fn helper_bounds_match_their_rules() {
        assert_eq!(count(1.0, 200), Some(1));
        assert_eq!(count(200.0, 200), Some(200));
        assert_eq!(count(0.5, 200), None);
        assert_eq!(count(201.0, 200), None);
        assert_eq!(count(2.5, 200), None);
        assert!(key("demo-1", 80, false));
        assert!(!key("Demo", 80, false));
        assert!(!key("-demo", 80, false));
        assert!(key("a_b", 80, true));
        assert!(!key("a_b", 80, false));
        assert_eq!(trim("\u{feff} demo "), "demo");
        assert!(text("  x  ", 2).is_ok());
        assert!(text("   ", 2).is_err());
        assert!(
            path(
                "teams/demo/team.mausteam.json",
                "teams/demo/",
                ".mausteam.json"
            )
            .is_ok()
        );
        assert!(
            path(
                "teams/demo\\team.mausteam.json",
                "teams/demo/",
                ".mausteam.json"
            )
            .is_err()
        );
        assert!(path("teams/demo/team.json", "teams/demo/", ".mausteam.json").is_err());
        let webp = STANDARD.encode(b"RIFFxxxxWEBPrest");
        assert!(valid_picture(&format!("data:image/webp;base64,{webp}")));
        assert!(!valid_picture("no-separator"));
    }

    #[test]
    fn pictures_need_magic_bytes_and_bounds() {
        let png = STANDARD.encode(b"\x89PNG\r\n\x1a\nrest");
        assert!(valid_picture(&format!("data:image/png;base64,{png}")));
        let jpeg = STANDARD.encode(b"\xff\xd8\xffrest");
        assert!(valid_picture(&format!("data:image/jpeg;base64,{jpeg}")));
        assert!(!valid_picture(&format!("data:image/png;base64,{jpeg}")));
        assert!(!valid_picture("data:image/gif;base64,R0lGODlhAQABAAAAACw="));
        assert!(!valid_picture("data:image/png;base64,!!!"));
        assert!(!valid_picture("data:image/png;base64,"));
        let oversized = "A".repeat(MAX_PICTURE_BYTES.div_ceil(3) * 4 + 1);
        assert!(!valid_picture(&format!(
            "data:image/png;base64,{oversized}"
        )));
    }
}
