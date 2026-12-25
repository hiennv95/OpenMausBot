//! The files beside a manifest that a template folder link reads: pinned Node `shared/share-folder.ts`
//! (`namedFolderFiles`, `isSkillFilePath`) and `shared/skill-files.ts` (`skillFilePathProblem`). Nothing else in the
//! folder is requested.
//!
//! Security invariant: a manifest can only name `skills/<name>/SKILL.md`, a file beside it under a plain relative path a
//! skill folder can hold, or `avatars/<key>.<png|jpg|jpeg|webp>`; at most 300 paths, in the order they are named.
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::sync::LazyLock;

pub const MAX_NAMED: usize = 300;

const LINE_BREAKS: [char; 4] = ['\n', '\r', '\u{2028}', '\u{2029}'];
const ANY_CHARACTER: &str = r"[^\n\r\x{2028}\x{2029}]";
const SECRET_NAME: &str = "^(?:~+\\.(?:env|pem|key|p12|pfx|keystore|jks|kdbx|ppk|gpg|asc|crt|cer|der)|env(?:\\.~*)?|id_(?:rsa|dsa|ecdsa|ed25519)(?:\\.pub)?|credentials?(?:\\.~*)?|secrets?(?:\\.~*)?|~+[-_.]secrets?\\.[a-z]+|tokens?\\.(?:json|txt|ya?ml)|auth\\.json|service[-_]?account~*\\.json|netrc|npmrc|pypirc)$";

#[derive(Default)]
struct Names {
    list: Vec<String>,
    seen: HashSet<String>,
}

impl Names {
    fn add(&mut self, path: String) {
        if self.list.len() < MAX_NAMED && self.seen.insert(path.clone()) {
            self.list.push(path);
        }
    }

    fn has(&self, path: &str) -> bool {
        self.seen.contains(path)
    }

    fn skill(&mut self, name: &Value) {
        if let Some(name) = name.as_str().filter(|name| skill_name(name)) {
            self.add(format!("skills/{name}/SKILL.md"));
        }
    }
}

fn skill_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.split('-').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

fn picture_path(path: &str) -> bool {
    let Some((key, extension)) = path
        .strip_prefix("avatars/")
        .and_then(|rest| rest.split_once('.'))
    else {
        return false;
    };
    let bytes = key.as_bytes();
    (1..=64).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..].iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        })
        && matches!(extension, "png" | "jpg" | "jpeg" | "webp")
}

fn skill_dir(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=64).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

fn unsafe_character(c: char) -> bool {
    c < ' ' || c == '\u{7f}' || "<>:\"|?*\\".contains(c)
}

fn windows_device(part: &str) -> bool {
    let lower = part.to_ascii_lowercase();
    let (stem, after) = match lower.split_once('.') {
        Some((stem, after)) => (stem, Some(after)),
        None => (lower.as_str(), None),
    };
    let named = matches!(stem, "con" | "prn" | "aux" | "nul")
        || ((stem.starts_with("com") || stem.starts_with("lpt")) && {
            let mut tail = stem[3..].chars();
            matches!(
                (tail.next(), tail.next()),
                (Some('0'..='9' | '¹' | '²' | '³'), None)
            )
        });
    named && after.is_none_or(|rest| !rest.contains(LINE_BREAKS))
}

fn secret_name(name: &str) -> bool {
    static SECRET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&SECRET_NAME.replace('~', ANY_CHARACTER)).expect("a fixed pattern")
    });
    SECRET.is_match(&name.to_ascii_lowercase())
}

/// Whether a file can sit beside SKILL.md at this path inside the skill's folder.
pub fn beside_skill(path: &str) -> bool {
    if path.is_empty() || path.encode_utf16().count() > 300 {
        return false;
    }
    let parts: Vec<&str> = path.split('/').collect();
    for part in &parts {
        if part.is_empty()
            || *part == "."
            || *part == ".."
            || part.chars().any(unsafe_character)
            || part.ends_with(['.', ' '])
            || windows_device(part)
            || part.len() > 120
            || part.starts_with('.')
        {
            return false;
        }
        let lower = part.to_lowercase();
        if matches!(
            lower.as_str(),
            "node_modules" | "__pycache__" | "venv" | "skill.md"
        ) {
            return false;
        }
    }
    parts.len() <= 6 && !parts.last().is_some_and(|last| secret_name(last))
}

/// Whether `path` is `skills/<name>/<file>` for a file beside the skill's SKILL.md that its folder can hold.
pub fn skill_file_path(path: &str) -> bool {
    let Some((skill, beside)) = path
        .strip_prefix("skills/")
        .and_then(|rest| rest.split_once('/'))
    else {
        return false;
    };
    skill_dir(skill)
        && !beside.is_empty()
        && !beside.contains(LINE_BREAKS)
        && beside != "SKILL.md"
        && beside_skill(beside)
}

fn array_index(key: &str) -> Option<u32> {
    if key.is_empty()
        || !key.bytes().all(|byte| byte.is_ascii_digit())
        || (key.len() > 1 && key.starts_with('0'))
    {
        return None;
    }
    key.parse::<u32>().ok().filter(|index| *index != u32::MAX)
}

fn in_object_order(map: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut indexed = Vec::new();
    let mut named = Vec::new();
    for (key, value) in map {
        match array_index(key) {
            Some(index) => indexed.push((index, key, value)),
            None => named.push((key, value)),
        }
    }
    indexed.sort_by_key(|(index, _, _)| *index);
    indexed
        .into_iter()
        .map(|(_, key, value)| (key, value))
        .chain(named)
        .collect()
}

/// The paths a version 2 manifest's front matter names besides the manifest: its skills, the files listed for them and
/// its bots' pictures. Empty for any other version.
pub fn named_folder_files(front: &Map<String, Value>) -> Vec<String> {
    if front.get("botmrr").and_then(Value::as_f64) != Some(2.0) {
        return Vec::new();
    }
    let mut names = Names::default();
    if let Some(Value::Array(skills)) = front.get("skills") {
        for name in skills {
            names.skill(name);
        }
    }
    if let Some(Value::Array(agents)) = front.get("agents") {
        for agent in agents {
            let Some(agent) = agent.as_object() else {
                continue;
            };
            if let Some(Value::Array(skills)) = agent.get("skills") {
                for name in skills {
                    names.skill(name);
                }
            }
            let picture = agent
                .get("appearance")
                .and_then(Value::as_object)
                .and_then(|appearance| appearance.get("avatar"))
                .and_then(Value::as_str);
            if let Some(picture) = picture.filter(|picture| picture_path(picture)) {
                names.add(picture.to_owned());
            }
        }
    }
    if let Some(Value::Object(listed)) = front.get("skillFiles") {
        for (skill, paths) in in_object_order(listed) {
            let Value::Array(paths) = paths else {
                continue;
            };
            if !names.has(&format!("skills/{skill}/SKILL.md")) {
                continue;
            }
            for path in paths.iter().filter_map(Value::as_str) {
                let full = format!("skills/{skill}/{path}");
                if skill_file_path(&full) {
                    names.add(full);
                }
            }
        }
    }
    names.list
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn named(front: Value) -> Vec<String> {
        named_folder_files(front.as_object().unwrap())
    }

    #[test]
    fn a_manifest_names_its_skills_their_files_and_its_pictures_in_that_order() {
        assert_eq!(
            named(json!({
                "botmrr": 2,
                "skills": ["triage", "triage", "Not-A-Name", 7, "-x", "a--b", "b-"],
                "agents": [
                    { "key": "lead", "skills": ["handover", "triage"], "appearance": { "avatar": "avatars/lead.png" } },
                    { "key": "watch", "appearance": { "avatar": "avatars/Watch.png" } },
                    { "key": "odd", "appearance": "x" },
                    "text",
                    ["array"],
                    { "key": "pic", "appearance": { "avatar": "avatars/pic_1.webp" } }
                ],
                "skillFiles": {
                    "triage": ["notes.md", "references/more.md", "../x.md", "SKILL.md", ".hidden", "notes.md"],
                    "handover": "not a list",
                    "unnamed": ["a.md"]
                }
            })),
            [
                "skills/triage/SKILL.md",
                "skills/handover/SKILL.md",
                "avatars/lead.png",
                "avatars/pic_1.webp",
                "skills/triage/notes.md",
                "skills/triage/references/more.md",
            ]
        );
    }

    #[test]
    fn only_a_version_2_manifest_names_files() {
        for front in [
            json!({ "botmrr": 1, "skills": ["a"] }),
            json!({ "botmrr": 3, "skills": ["a"] }),
            json!({ "botmrr": "2", "skills": ["a"] }),
            json!({ "skills": ["a"] }),
        ] {
            assert_eq!(named(front), Vec::<String>::new());
        }
        assert_eq!(
            named(json!({ "botmrr": 2.0, "skills": ["a"] })),
            ["skills/a/SKILL.md"]
        );
    }

    #[test]
    fn a_picture_is_a_plain_key_under_avatars_with_a_picture_extension() {
        for good in [
            "avatars/a.png",
            "avatars/a-b_c.jpg",
            "avatars/a.jpeg",
            "avatars/0.webp",
        ] {
            assert!(picture_path(good), "{good}");
        }
        for bad in [
            "avatars/.png",
            "avatars/A.png",
            "avatars/_a.png",
            "avatars/a.gif",
            "avatars/a.png.png",
            "avatars/a/b.png",
            "avatar/a.png",
            "avatars/",
            "x/avatars/a.png",
            format!("avatars/{}.png", "a".repeat(65)).as_str(),
        ] {
            assert!(!picture_path(bad), "{bad}");
        }
        assert!(picture_path(&format!("avatars/{}.png", "a".repeat(64))));
    }

    #[test]
    fn a_skill_name_is_lowercase_words_joined_by_single_hyphens() {
        for good in ["a", "triage", "a-b-c", "a1", "123", "a".repeat(64).as_str()] {
            assert!(skill_name(good), "{good}");
        }
        for bad in [
            "",
            "A",
            "a_b",
            "-a",
            "a-",
            "a--b",
            "a b",
            "a.b",
            "a".repeat(65).as_str(),
        ] {
            assert!(!skill_name(bad), "{bad}");
        }
    }

    #[test]
    fn files_beside_a_skill_keep_to_names_a_skill_folder_can_hold() {
        for good in [
            "notes.md",
            "references/more.md",
            "a/b/c/d/e/f.txt",
            "C# examples.md",
            "URL%20encoding.md",
            "\u{4E2D}\u{6587}.md",
            "scripts/run.py",
            "conf.ini",
            "tokens.md",
            "notenv",
            "my-secret",
            "environment.md",
        ] {
            assert!(beside_skill(good), "{good}");
        }
        for bad in [
            "",
            "/a",
            "a//b",
            "./a",
            "../a",
            "a/../b",
            ".hidden",
            "a/.hidden",
            "a/b/c/d/e/f/g.txt",
            "a.",
            "a ",
            "a/b.",
            "con",
            "CON.txt",
            "Com1.md",
            "lpt\u{b9}.log",
            "aux.x.y",
            "nul",
            "SKILL.md",
            "sub/skill.md",
            "node_modules/x.js",
            "Node_Modules/x.js",
            "a/__pycache__/x.pyc",
            "venv/x",
            "a<b",
            "a>b",
            "a:b",
            "a\"b",
            "a|b",
            "a?b",
            "a*b",
            "a\\b",
            "a\tb",
            "a\u{7f}b",
            "x.env",
            "key.pem",
            "server.key",
            "id_rsa",
            "id_ed25519.pub",
            ".env",
            "env",
            "env.local",
            "credentials",
            "credentials.json",
            "secret",
            "secrets.yml",
            "my-secret.json",
            "my_secrets.txt",
            "x.secret.yaml",
            "token.json",
            "tokens.txt",
            "token.yml",
            "auth.json",
            "service-account.json",
            "serviceaccount-prod.json",
            "netrc",
            "npmrc",
            "pypirc",
            "a.PEM",
            "ID_RSA",
            "a".repeat(121).as_str(),
            format!("{}/b", "a".repeat(300)).as_str(),
        ] {
            assert!(!beside_skill(bad), "{bad:?}");
        }
        assert!(beside_skill(&"a".repeat(120)));
        assert!(beside_skill(&format!("{}/b", "a".repeat(100))));
    }

    #[test]
    fn a_skill_file_path_is_the_skill_folder_then_a_file_beside_its_skill_md() {
        assert!(skill_file_path("skills/a/notes.md"));
        assert!(skill_file_path("skills/a-b-/x/y.md"));
        for bad in [
            "skills/a/SKILL.md",
            "skills/a/",
            "skills/a",
            "skills/A/x.md",
            "skills/-a/x.md",
            "skills//x.md",
            "skill/a/x.md",
            "skills/a/x\ny.md",
            "skills/a/x\ry.md",
            "skills/a/x\u{2028}y.md",
            "skills/a/x\u{2029}y.md",
            format!("skills/{}/x.md", "a".repeat(65)).as_str(),
        ] {
            assert!(!skill_file_path(bad), "{bad:?}");
        }
        assert!(skill_file_path(&format!("skills/{}/x.md", "a".repeat(64))));
    }

    #[test]
    fn a_line_break_after_a_dot_keeps_a_name_from_matching_a_device_or_a_secret_pattern() {
        assert!(!beside_skill("con.txt"));
        assert!(beside_skill("con.\u{2028}x"));
        assert!(!beside_skill("secret.txt"));
        assert!(beside_skill("secret.\u{2028}x"));
        assert!(beside_skill("x.\u{212A}ey"));
        assert!(!beside_skill("a.KEY"));
    }

    #[test]
    fn skill_files_of_number_named_skills_come_first_in_ascending_order_as_a_javascript_object_lists_them()
     {
        assert_eq!(
            named(json!({
                "botmrr": 2,
                "skills": ["b", "10", "2", "a"],
                "skillFiles": { "b": ["1.md"], "10": ["1.md"], "2": ["1.md"], "a": ["1.md"] }
            })),
            [
                "skills/b/SKILL.md",
                "skills/10/SKILL.md",
                "skills/2/SKILL.md",
                "skills/a/SKILL.md",
                "skills/2/1.md",
                "skills/10/1.md",
                "skills/b/1.md",
                "skills/a/1.md",
            ]
        );
    }

    #[test]
    fn at_most_300_paths_are_named() {
        let skills: Vec<String> = (0..400).map(|n| format!("s{n}")).collect();
        let names = named(json!({ "botmrr": 2, "skills": skills }));
        assert_eq!(names.len(), MAX_NAMED);
        assert_eq!(names[299], "skills/s299/SKILL.md");
    }
}
