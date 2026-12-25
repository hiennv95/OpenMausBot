use crate::{
    banner_check::{banner_mime, without_picture_metadata},
    botmrr::export::{
        BotIn, Input, Installed, Picture, Responder, RoomIn, RoutineIn, SkillIn, Skip, Target,
    },
};
use omb_backend::{
    registry::{Part, RequiredApp, read_leased_part},
    skills::{
        files::read_no_follow,
        own::{CHANGED_WARNING, OwnSkills},
    },
    template_privacy::TemplatePrivacy,
    workspace_lease::WorkspaceLease,
};
use regex::Regex;
use serde_json::Value;
use std::{collections::HashSet, path::Path, sync::LazyLock};
use unicode_normalization::UnicodeNormalization;

const AVATAR_MAX_BYTES: usize = 64 * 1024;
const ATTACHMENT_READ: u64 = 2 * 1024 * 1024;
const SKILL_FILE_READ: u64 = 1024 * 1024;
const FILES_PER_SKILL: usize = 30;
const FILE_BYTES: usize = 128 * 1024;
const FILES_BYTES: usize = 512 * 1024;
const DEPTH: usize = 6;
const SEGMENT_BYTES: usize = 120;
const ROUTINES_LIMIT: u64 = 8 * 1024 * 1024;
const CONTEXTS_LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(super) enum Which<'a> {
    Bot(&'a str),
    Department(&'a str),
}

pub(super) enum Refusal {
    Missing,
    NoBots,
    Unreadable,
}

fn text(record: &Value, field: &str) -> String {
    record[field].as_str().unwrap_or_default().to_owned()
}

fn present(record: &Value, field: &str) -> Option<String> {
    record[field]
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn read_file(path: &Path, limit: u64) -> Option<Vec<u8>> {
    read_no_follow(path, Some(limit))
}

fn json_file(root: &Path, name: &str, limit: u64) -> Result<Option<Value>, Refusal> {
    let path = root.join(name);
    match path.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Ok(details) if details.is_file() => {}
        _ => return Err(Refusal::Unreadable),
    }
    let bytes = read_file(&path, limit).ok_or(Refusal::Unreadable)?;
    omb_backend::json_input::from_slice(&bytes)
        .map(Some)
        .map_err(|_| Refusal::Unreadable)
}

/// A bot's picture ready to travel: its metadata taken out, at most 64 KB, a PNG, JPEG or WebP.
fn picture(root: &Path, url: &str) -> Result<Picture, &'static str> {
    let name = url
        .strip_prefix("/api/attachments/")
        .filter(|name| {
            name.rsplit_once('.').is_some_and(|(stem, _)| {
                !stem.is_empty() && stem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        })
        .ok_or("picture_invalid")?;
    let bytes = read_file(&root.join("attachments").join(name), ATTACHMENT_READ)
        .ok_or("picture_invalid")?;
    let cleaned = without_picture_metadata(&bytes).ok_or("picture_invalid")?;
    let mime = banner_mime(&cleaned).ok_or("picture_invalid")?;
    if cleaned.len() > AVATAR_MAX_BYTES {
        return Err("picture_too_large");
    }
    Ok(Picture {
        mime,
        bytes: cleaned,
    })
}

static WINDOWS_DEVICE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³])(?:\..*)?$").expect("device")
});
static SECRET_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(?:.+\.(?:env|pem|key|p12|pfx|keystore|jks|kdbx|ppk|gpg|asc|crt|cer|der)|env(?:\..*)?|id_(?:rsa|dsa|ecdsa|ed25519)(?:\.pub)?|credentials?(?:\..*)?|secrets?(?:\..*)?|.+[-_.]secrets?\.[a-z]+|tokens?\.(?:json|txt|ya?ml)|auth\.json|service[-_]?account.*\.json|netrc|npmrc|pypirc)$",
    )
    .expect("secret names")
});

/// `skillFilePathProblem` in `shared/skill-files.ts`.
fn path_problem(path: &str) -> Option<&'static str> {
    if path.is_empty() || path.encode_utf16().count() > 300 {
        return Some("name");
    }
    let parts: Vec<&str> = path.split('/').collect();
    for part in &parts {
        let unsafe_char = |c: char| c < ' ' || c == '\u{7f}' || "<>:\"|?*\\".contains(c);
        if part.is_empty()
            || *part == "."
            || *part == ".."
            || part.chars().any(unsafe_char)
            || part.ends_with(['.', ' '])
            || WINDOWS_DEVICE.is_match(part)
            || part.len() > SEGMENT_BYTES
        {
            return Some("name");
        }
        if part.starts_with('.') {
            return Some("hidden");
        }
        let lower = part.to_lowercase();
        if matches!(lower.as_str(), "node_modules" | "__pycache__" | "venv") {
            return Some("generated");
        }
        if lower == "skill.md" {
            return Some("name");
        }
    }
    if parts.len() > DEPTH {
        return Some("deep");
    }
    SECRET_NAME
        .is_match(parts[parts.len() - 1])
        .then_some("secret_name")
}

fn holds_secret(text: &str) -> bool {
    let mut probe = TemplatePrivacy::new([], "", &[]);
    probe.field(text);
    probe.contains_credential() || probe.redacted_fields() > 0
}

fn file_text(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes).ok()?;
    (!text.contains('\0') && !text.contains('\u{fffd}')).then_some(text)
}

fn refusal_words(reason: &str) -> &'static str {
    match reason {
        "name" => "has a name a skill folder can't hold",
        "hidden" => "is hidden",
        "generated" => "is in a generated folder",
        "deep" => "is too deep in folders",
        "secret_name" => "is named like a key or password file",
        "binary" => "isn't a text file",
        "large" => "is larger than 128 KB",
        "secret" => "looks like it holds a key or password",
        "duplicate" => "has the same name as another file",
        _ => "is past the skill's file limit",
    }
}

type Admitted = (Vec<(String, String)>, Vec<(String, &'static str)>);

/// `admitSkillFiles`: what of a skill's files can travel, shallow files first; the rest with why.
fn admit(files: Vec<(String, Option<Vec<u8>>)>) -> Admitted {
    let mut ordered = files;
    ordered.sort_by(|a, b| {
        a.0.split('/')
            .count()
            .cmp(&b.0.split('/').count())
            .then_with(|| a.0.cmp(&b.0))
    });
    let mut kept: Vec<(String, String)> = Vec::new();
    let mut refused: Vec<(String, &'static str)> = Vec::new();
    let mut held: HashSet<String> = HashSet::new();
    let mut total = 0;
    for (path, bytes) in ordered {
        let problem = path_problem(&path).or_else(|| match bytes.as_deref() {
            None => Some("large"),
            Some(bytes) => match file_text(bytes) {
                None => Some("binary"),
                Some(text) if text.len() > FILE_BYTES => Some("large"),
                Some(text) => holds_secret(text).then_some("secret"),
            },
        });
        if let Some(reason) = problem {
            refused.push((path, reason));
            continue;
        }
        let content = String::from_utf8(bytes.unwrap_or_default()).expect("checked as text");
        let key: String = path.nfc().collect::<String>().to_lowercase();
        if held.contains(&key) {
            refused.push((path, "duplicate"));
        } else if kept.len() >= FILES_PER_SKILL || total + content.len() > FILES_BYTES {
            refused.push((path, "full"));
        } else {
            held.insert(key);
            total += content.len();
            kept.push((path, content));
        }
    }
    (kept, refused)
}

struct Skills {
    list: Vec<SkillIn>,
    changed: Vec<Skip>,
    off: Vec<Skip>,
    file_skips: Vec<String>,
}

fn skills_of(root: &Path, bot: &str, name: &str, department: bool) -> Skills {
    let own = OwnSkills::new(root.to_path_buf());
    let mut out = Skills {
        list: Vec::new(),
        changed: Vec::new(),
        off: Vec::new(),
        file_skips: Vec::new(),
    };
    let where_ = if department {
        format!("{name}: ")
    } else {
        String::new()
    };
    for listing in own.list(bot) {
        let Some(skill) = listing["name"].as_str() else {
            continue;
        };
        let part = format!("{where_}skills[{skill}]");
        let changed = listing["warnings"]
            .as_array()
            .is_some_and(|warnings| warnings.iter().any(|warning| warning == CHANGED_WARNING));
        if changed {
            out.changed.push(Skip {
                part,
                reason: "skill_changed",
            });
            continue;
        }
        if listing["enabled"] != true {
            out.off.push(Skip {
                part,
                reason: "skill_off",
            });
            continue;
        }
        let Some(markdown) = own.read_file(bot, skill) else {
            out.changed.push(Skip {
                part,
                reason: "skill_changed",
            });
            continue;
        };
        let folder = own.workspace_dir(bot).join("skills").join(skill);
        let mut stored: Vec<(String, Option<Vec<u8>>)> = Vec::new();
        let mut gone = false;
        for path in strings(&listing["files"]) {
            if path_problem(&path).is_some() {
                stored.push((path, Some(Vec::new())));
                continue;
            }
            let target = folder.join(&path);
            match read_no_follow(&target, Some(SKILL_FILE_READ)) {
                Some(bytes) => stored.push((path, Some(bytes))),
                None if target
                    .symlink_metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.len() > SKILL_FILE_READ) =>
                {
                    stored.push((path, None));
                }
                None => gone = true,
            }
        }
        if gone {
            let words = format!("the files beside skill {skill}, which changed since they came in");
            if !out.file_skips.contains(&words) {
                out.file_skips.push(words);
            }
        }
        let (files, refused) = if gone {
            (Vec::new(), Vec::new())
        } else {
            admit(stored)
        };
        for (path, reason) in refused {
            let words = format!("{skill}/{path}, which {}", refusal_words(reason));
            if !out.file_skips.contains(&words) {
                out.file_skips.push(words);
            }
        }
        out.list.push(SkillIn {
            name: skill.to_owned(),
            text: markdown,
            files,
        });
    }
    out
}

fn bot_of(root: &Path, record: &Value, department: bool, skills: Skills) -> (BotIn, Skills) {
    let crop = record["avatarCrop"].as_str().unwrap_or_default();
    let url = present(record, "avatarUrl").filter(|_| crop != "mascot");
    let avatar = url.as_deref().map(|url| {
        picture(root, url).map(|picture| {
            let crop = match crop {
                "rounded" => "rounded",
                "square" => "square",
                _ => "circle",
            };
            (picture, crop)
        })
    });
    let package = &record["installedPackage"];
    let installed = match (
        package["id"].as_str(),
        package["agentKey"].as_str(),
        serde_json::from_value::<Vec<RequiredApp>>(package["requiredApps"].clone()),
    ) {
        (Some(id), Some(agent_key), Ok(apps)) => Some(Installed {
            id: id.to_owned(),
            agent_key: agent_key.to_owned(),
            apps,
        }),
        _ => None,
    };
    let mut uses = strings(&record["mcpServers"]);
    if let Some(tools) = record["connectorTools"].as_object() {
        uses.extend(tools.keys().cloned());
    }
    let bot = BotIn {
        id: text(record, "id"),
        name: text(record, "name"),
        title: text(record, "title"),
        description: text(record, "description"),
        soul: text(record, "soul"),
        color: present(record, "color").unwrap_or_else(|| "cyan".to_owned()),
        mascot_expression: present(record, "mascotExpression"),
        mascot_body: present(record, "mascotBody"),
        chief: department && record["chiefOfStaff"] == true,
        record_browser_steps: record["recordBrowserSteps"] == true,
        installed,
        avatar,
        picture_url: url,
        skills: Vec::new(),
        uses,
        tools_off: strings(&record["toolsOff"]),
    };
    (bot, skills)
}

fn responder(record: &Value) -> Responder {
    let responder = &record["defaultResponder"];
    match responder["kind"].as_str() {
        Some("member") => Responder::Member(text(responder, "botId")),
        Some("everyone") => Responder::Everyone,
        Some("auto") => Responder::Auto(present(responder, "fallbackBotId")),
        _ => Responder::Mentions,
    }
}

fn routines_of(root: &Path) -> Result<Vec<RoutineIn>, Refusal> {
    let Some(file) = json_file(root, "routines.json", ROUTINES_LIMIT)? else {
        return Ok(Vec::new());
    };
    let rows = file["routines"].as_array().ok_or(Refusal::Unreadable)?;
    Ok(rows
        .iter()
        .map(|row| RoutineIn {
            id: text(row, "id"),
            name: text(row, "name"),
            bot_id: text(row, "botId"),
            target: match row["target"].as_str() {
                Some("room-goal") => Target::Goal,
                Some("room-message") => Target::Message,
                _ => Target::Bot,
            },
            group_id: present(row, "groupId"),
            prompt: text(row, "prompt"),
            run_on: row["runOn"].clone(),
            schedule: row["schedule"].clone(),
            duration_minutes: row["durationMinutes"].clone(),
            timeout_minutes: row.get("timeoutMinutes").filter(|v| !v.is_null()).cloned(),
            queue: row["overlap"] == "queue",
            continuity: row["continuity"] == true,
            run_on_startup: row["runOnStartup"] == true,
            has_attachments: row["attachments"].as_array().is_some_and(|a| !a.is_empty()),
        })
        .collect())
}

fn brief_of(root: &Path, section: &str) -> Option<String> {
    let file = json_file(root, "section-contexts.json", CONTEXTS_LIMIT).ok()??;
    file["contexts"][section]["text"]
        .as_str()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// What `build` in `server/share.ts` reads: the bots, their skills and pictures, the department's rooms, routines
/// and brief. `shown` holds the bots the person can see; none outside it is looked at.
pub(super) fn collect(
    lease: &WorkspaceLease,
    shown: &HashSet<String>,
    which: Which<'_>,
) -> Result<Input, Refusal> {
    let root = lease.directory();
    let stored = read_leased_part(lease, Part::Bots).map_err(|_| Refusal::Unreadable)?;
    let records = stored.as_array().ok_or(Refusal::Unreadable)?;
    let visible = |record: &Value| {
        record["hidden"] != true && record["id"].as_str().is_some_and(|id| shown.contains(id))
    };
    let (department, selected): (bool, Vec<&Value>) = match which {
        Which::Bot(id) => (
            false,
            records
                .iter()
                .filter(|record| record["id"] == id && visible(record))
                .collect(),
        ),
        Which::Department(name) => (
            true,
            records
                .iter()
                .filter(|record| {
                    visible(record) && record["section"].as_str().unwrap_or_default().trim() == name
                })
                .collect(),
        ),
    };
    if selected.is_empty() {
        return Err(if department {
            Refusal::NoBots
        } else {
            Refusal::Missing
        });
    }
    let mut changed: Vec<Skip> = Vec::new();
    let mut off: Vec<Skip> = Vec::new();
    let mut file_skips: Vec<String> = Vec::new();
    let mut bots: Vec<BotIn> = Vec::new();
    for record in &selected {
        let id = record["id"].as_str().unwrap_or_default();
        let name = record["name"].as_str().unwrap_or_default();
        let skills = skills_of(root, id, name, department);
        let (mut bot, skills) = bot_of(root, record, department, skills);
        changed.extend(skills.changed);
        off.extend(skills.off);
        for words in skills.file_skips {
            if !file_skips.contains(&words) {
                file_skips.push(words);
            }
        }
        bot.skills = skills.list;
        bots.push(bot);
    }
    changed.extend(off);
    let mut input = Input {
        section: None,
        bots,
        rooms: Vec::new(),
        routines: routines_of(root)?,
        brief: None,
        skipped: changed,
        file_skips,
    };
    if let Which::Department(name) = which {
        input.section = Some(name.to_owned());
        input.brief = brief_of(root, name);
        let rooms = read_leased_part(lease, Part::Rooms).map_err(|_| Refusal::Unreadable)?;
        input.rooms = rooms
            .as_array()
            .ok_or(Refusal::Unreadable)?
            .iter()
            .filter(|room| {
                room["dm"] != true && room["section"].as_str().unwrap_or_default().trim() == name
            })
            .map(|room| RoomIn {
                id: text(room, "id"),
                name: text(room, "name"),
                members: strings(&room["memberIds"]),
                bulletin: text(room, "bulletin"),
                responder: responder(room),
            })
            .collect();
    }
    Ok(input)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn skill_file_names_follow_skill_files_ts() {
        for (path, problem) in [
            ("scripts/run.sh", None),
            ("references/a/b.md", None),
            ("", Some("name")),
            ("a//b", Some("name")),
            ("../x", Some("name")),
            ("a/b.", Some("name")),
            ("a/NUL.txt", Some("name")),
            ("a/SKILL.md", Some("name")),
            ("a/bad:name", Some("name")),
            (".hidden/x", Some("hidden")),
            ("a/.env", Some("hidden")),
            ("node_modules/x.js", Some("generated")),
            ("a/b/c/d/e/f/g.md", Some("deep")),
            ("config/.npmrc", Some("hidden")),
            ("config/npmrc", Some("secret_name")),
            ("keys/id_rsa", Some("secret_name")),
            ("deploy.pem", Some("secret_name")),
            ("a/credentials.json", Some("secret_name")),
        ] {
            assert_eq!(path_problem(path), problem, "{path}");
        }
        assert_eq!(path_problem(&"x".repeat(301)), Some("name"));
        assert_eq!(
            path_problem(&format!("a/{}", "y".repeat(121))),
            Some("name")
        );
    }

    #[test]
    fn admitted_files_are_shallow_first_text_and_free_of_credentials() {
        let files = vec![
            ("deep/er/z.md".to_owned(), Some(b"deep".to_vec())),
            ("b.md".to_owned(), Some(b"B".to_vec())),
            ("a.md".to_owned(), Some(b"A".to_vec())),
            ("A.md".to_owned(), Some(b"dup".to_vec())),
            ("pic.png".to_owned(), Some(vec![0x89, b'P', 0, 1])),
            ("big.txt".to_owned(), Some(vec![b'x'; FILE_BYTES + 1])),
            ("huge.txt".to_owned(), None),
            (
                "keys.md".to_owned(),
                Some(b"token sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH".to_vec()),
            ),
            ("plain.env".to_owned(), Some(b"X=1".to_vec())),
        ];
        let (kept, refused) = admit(files);
        let kept: Vec<&str> = kept.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(kept, ["A.md", "b.md", "deep/er/z.md"]);
        let why = |path: &str| {
            refused
                .iter()
                .find(|(name, _)| name == path)
                .map(|(_, reason)| *reason)
        };
        assert_eq!(why("a.md"), Some("duplicate"));
        assert_eq!(why("pic.png"), Some("binary"));
        assert_eq!(why("big.txt"), Some("large"));
        assert_eq!(why("huge.txt"), Some("large"));
        assert_eq!(why("keys.md"), Some("secret"));
        assert_eq!(why("plain.env"), Some("secret_name"));
    }

    #[test]
    fn a_skill_folder_holds_at_most_thirty_files() {
        let files: Vec<(String, Option<Vec<u8>>)> = (0..32)
            .map(|n| (format!("f{n:02}.md"), Some(b"x".to_vec())))
            .collect();
        let (kept, refused) = admit(files);
        assert_eq!(kept.len(), 30);
        assert_eq!(
            refused,
            vec![("f30.md".to_owned(), "full"), ("f31.md".to_owned(), "full")]
        );
    }

    #[test]
    fn pictures_are_cleaned_sized_and_read_from_attachments_only() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("attachments")).unwrap();
        fs::write(root.path().join("attachments/odd.gif"), b"GIF89a").unwrap();
        assert!(matches!(
            picture(root.path(), "/api/attachments/odd.gif"),
            Err("picture_invalid")
        ));
        assert!(matches!(
            picture(root.path(), "/api/attachments/missing.png"),
            Err("picture_invalid")
        ));
        assert!(matches!(
            picture(root.path(), "/api/attachments/../x.png"),
            Err("picture_invalid")
        ));
        assert!(matches!(
            picture(root.path(), "https://example.com/a.png"),
            Err("picture_invalid")
        ));
    }

    #[test]
    fn routines_and_briefs_come_from_their_files() {
        let root = tempfile::tempdir().unwrap();
        assert!(routines_of(root.path()).ok().unwrap().is_empty());
        fs::write(root.path().join("routines.json"), "[]").unwrap();
        assert!(routines_of(root.path()).is_err());
        fs::write(
            root.path().join("routines.json"),
            r#"{"version":1,"routines":[{"id":"r","name":"N","botId":"b","target":"room-goal","groupId":"g","prompt":"P","runOn":"maus","schedule":{"type":"once","at":1},"durationMinutes":5,"overlap":"queue","attachments":[{}]}]}"#,
        )
        .unwrap();
        let rows = routines_of(root.path()).ok().unwrap();
        assert!(rows[0].target == Target::Goal && rows[0].queue && rows[0].has_attachments);
        assert_eq!(rows[0].group_id.as_deref(), Some("g"));
        assert_eq!(brief_of(root.path(), "Crew"), None);
        fs::write(
            root.path().join("section-contexts.json"),
            r#"{"contexts":{"Crew":{"text":"  Ship it \n"},"Empty":{"text":"  "}}}"#,
        )
        .unwrap();
        assert_eq!(brief_of(root.path(), "Crew").as_deref(), Some("Ship it"));
        assert_eq!(brief_of(root.path(), "Empty"), None);
    }

    #[test]
    fn a_stored_bot_record_becomes_a_bot_in() {
        let root = tempfile::tempdir().unwrap();
        let record = serde_json::json!({
            "id": "b1", "name": "Ann", "title": "Lead", "color": "cyan", "chiefOfStaff": true,
            "mcpServers": ["github"], "connectorTools": { "slack": {} }, "toolsOff": ["Bash"],
            "recordBrowserSteps": true, "avatarCrop": "mascot", "avatarUrl": "/api/attachments/a.png",
            "installedPackage": { "id": "crew", "agentKey": "ann", "requiredApps": [] },
        });
        let empty = Skills {
            list: vec![],
            changed: vec![],
            off: vec![],
            file_skips: vec![],
        };
        let (bot, _) = bot_of(root.path(), &record, true, empty);
        assert!(
            bot.chief
                && bot.record_browser_steps
                && bot.avatar.is_none()
                && bot.picture_url.is_none()
        );
        assert_eq!(bot.uses, ["github", "slack"]);
        assert_eq!(bot.tools_off, ["Bash"]);
        assert_eq!(
            bot.installed.as_ref().map(|p| p.agent_key.as_str()),
            Some("ann")
        );
        let empty = Skills {
            list: vec![],
            changed: vec![],
            off: vec![],
            file_skips: vec![],
        };
        let (alone, _) = bot_of(root.path(), &record, false, empty);
        assert!(!alone.chief);
    }
}
