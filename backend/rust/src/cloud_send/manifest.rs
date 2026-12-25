//! What a move compares of this server: each bot's parts and the other items of `GET /api/cloud-send`, each as a short
//! content hash. Pinned Node: server/cloud-send.ts, electron/cloud-send-parts.mjs, shared/package-format.ts (`canonicalJson`).

use crate::js_data;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

/// A part with no value.
pub const EMPTY: &str = "-";

/// A bot's parts, each the fields `PATCH /api/bots/:id` takes for it.
const BOT_PARTS: [(&str, &[&str]); 11] = [
    ("name", &["name"]),
    ("title", &["title"]),
    ("description", &["description"]),
    ("soul", &["soul"]),
    (
        "look",
        &[
            "color",
            "mascotExpression",
            "mascotBody",
            "avatarCrop",
            "avatarZoom",
            "avatarFocusX",
            "avatarFocusY",
        ],
    ),
    ("model", &["modelSelection"]),
    ("access", &["approvalMode", "alwaysAllow"]),
    (
        "voice",
        &["speakReplies", "replyStyle", "voice", "voiceNotes"],
    ),
    (
        "tools",
        &[
            "browser",
            "composio",
            "connectorTools",
            "connectorScopes",
            "outbound",
            "xResearch",
            "mcpServers",
            "toolScope",
        ],
    ),
    (
        "memory",
        &["memoryEnabled", "memoryUpkeep", "memoryLearnAboutMe"],
    ),
    ("team", &["section"]),
];
const HABITS: (&str, &[&str]) = (
    "habits",
    &[
        "notifications",
        "parkDirectMessages",
        "helperModel",
        "cacheKeepWarm",
        "recordBrowserSteps",
    ],
);
/// What only a move compares of a bot, each set over the move's own route under the same name.
const MOVE_BOT_PARTS: [(&str, &[&str]); 9] = [
    ("archived", &["hidden"]),
    ("pinned", &["pinned"]),
    ("chief", &["chiefOfStaff", "managedSections"]),
    ("helper", &["defaultBot", "sidebarHidden", "welcomed"]),
    ("fallback", &["fallback"]),
    ("projects", &["projects"]),
    ("playbooks", &["playbooks"]),
    ("package", &["installedPackage"]),
    ("library", &["assignedSkills"]),
];
/// What a bot's move into a team never carries.
const TEAM_HELD_PARTS: [&str; 2] = ["chief", "helper"];

/// How JavaScript writes a number (`Number.prototype.toString`), as `JSON.stringify` does.
pub fn js_number(number: f64) -> String {
    if !number.is_finite() {
        return "null".to_owned();
    }
    if number == 0.0 {
        return "0".to_owned();
    }
    let shown = format!("{:e}", number.abs());
    let (mantissa, exponent) = shown.split_once('e').unwrap_or((&shown, "0"));
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = i32::try_from(digits.len()).unwrap_or(i32::MAX);
    let n = exponent.parse::<i32>().unwrap_or(0) + 1;
    let sign = if number < 0.0 { "-" } else { "" };
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let power = n - 1;
        let sign_of = if power < 0 { '-' } else { '+' };
        if k == 1 {
            format!("{digits}e{sign_of}{}", power.abs())
        } else {
            format!("{}.{}e{sign_of}{}", &digits[..1], &digits[1..], power.abs())
        }
    };
    format!("{sign}{body}")
}

/// Sorted keys (UTF-16 order), no whitespace, leaves as `JSON.stringify` writes them.
pub fn canonical_json(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => js_number(number.as_f64().unwrap_or(f64::NAN)),
        Value::String(text) => serde_json::to_string(text).unwrap_or_default(),
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(canonical_json)
                .collect::<Vec<_>>()
                .join(",")
        ),
        Value::Object(fields) => {
            let mut keys: Vec<&String> = fields.keys().collect();
            keys.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
            let body: Vec<String> = keys
                .into_iter()
                .map(|key| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(key).unwrap_or_default(),
                        canonical_json(&fields[key])
                    )
                })
                .collect();
            format!("{{{}}}", body.join(","))
        }
    }
}

/// Nothing at all: absent, null, an empty text, list or record.
fn empty(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::String(text)) => text.is_empty(),
        Some(Value::Array(items)) => items.is_empty(),
        Some(Value::Object(fields)) => fields.is_empty(),
        Some(_) => false,
    }
}

pub fn sha256_24(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(24);
    for byte in &digest[..12] {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// `-` for nothing at all, so a part My Cloud has no value for is told apart from one it changed.
pub fn part_hash(value: Option<&Value>) -> String {
    if empty(value) {
        return EMPTY.to_owned();
    }
    let value = value.expect("a value that is not empty is there");
    if let Value::Object(fields) = value {
        let kept: Map<String, Value> = fields
            .iter()
            .filter(|(_, field)| !empty(Some(field)))
            .map(|(name, field)| (name.clone(), field.clone()))
            .collect();
        if kept.is_empty() {
            return EMPTY.to_owned();
        }
        return sha256_24(canonical_json(&Value::Object(kept)).as_bytes());
    }
    sha256_24(canonical_json(value).as_bytes())
}

fn parts_of(bot: &Value, parts: &[(&str, &[&str])], into: &mut Map<String, Value>) {
    for (part, names) in parts {
        let hash = if let [name] = names {
            part_hash(bot.get(*name))
        } else {
            let fields: Map<String, Value> = names
                .iter()
                .filter_map(|name| {
                    bot.get(*name)
                        .map(|value| ((*name).to_owned(), value.clone()))
                })
                .collect();
            part_hash(Some(&Value::Object(fields)))
        };
        into.insert((*part).to_owned(), Value::String(hash));
    }
}

/// A bot's parts, and its picture's hash (`-` where it has none, or the stored file cannot be read).
pub fn bot_parts(bot: &Value, picture: &str) -> Map<String, Value> {
    let mut parts = Map::new();
    parts_of(bot, &BOT_PARTS, &mut parts);
    parts_of(bot, &[HABITS], &mut parts);
    parts.insert("picture".to_owned(), Value::String(picture.to_owned()));
    parts
}

/// `^/api/attachments/[A-Za-z0-9-]+\.(?:png|jpg|gif|webp)$`: the stored name of a bot's picture.
pub fn avatar_name(url: &str) -> Option<&str> {
    let name = url.strip_prefix("/api/attachments/")?;
    let (stem, extension) = name.rsplit_once('.')?;
    (!stem.is_empty()
        && stem
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        && matches!(extension, "png" | "jpg" | "gif" | "webp"))
    .then_some(name)
}

pub fn move_bot_parts(bot: &Value) -> Map<String, Value> {
    let mut parts = Map::new();
    parts_of(bot, &MOVE_BOT_PARTS, &mut parts);
    parts
}

fn truthy(value: Option<&Value>) -> bool {
    super::chats::truthy(value)
}

/// A bot nobody has touched since it was made: left out, so it never lands beside My Cloud's own starter.
fn unused(bot: &Value, skills: usize, greeting_only: bool, in_room: bool, automated: bool) -> bool {
    bot.get("soul")
        .and_then(Value::as_str)
        .is_none_or(|soul| js_data::trim(soul).is_empty())
        && !truthy(bot.get("title"))
        && !truthy(bot.get("description"))
        && !truthy(bot.get("avatarUrl"))
        && !truthy(bot.get("sidebarHidden"))
        && !truthy(bot.get("welcomed"))
        && skills == 0
        && bot
            .get("tasks")
            .and_then(Value::as_array)
            .is_none_or(|tasks| tasks.len() <= 1)
        && greeting_only
        && !in_room
        && !automated
}

/// A bot's own skill as a move compares it.
pub struct SkillRow {
    pub name: String,
    pub sha256: String,
    pub enabled: bool,
}

/// A library skill whose text reads back intact.
pub struct LibraryRow {
    pub name: String,
    pub sha256: String,
    pub state: String,
}

/// What a summary reads of this server beyond the bots themselves.
pub struct Sources<'a> {
    /// A bot's own skills, by name.
    pub skills: &'a dyn Fn(&str) -> Vec<SkillRow>,
    /// The library, in the order Node lists it.
    pub library: &'a [LibraryRow],
    pub app_version: String,
    pub bots: &'a [Value],
    /// The bot's conversation holds only the greeting a new bot starts with, still under this name.
    pub greeting_only: &'a dyn Fn(&str, &str) -> bool,
    /// The bot is in a room.
    pub in_room: &'a dyn Fn(&str) -> bool,
    /// The bots a copy brought here from another computer.
    pub brought: &'a HashSet<String>,
    /// The hash of a bot's stored picture, or `-`.
    pub picture: &'a dyn Fn(&str) -> String,
    pub profile: Option<&'a Value>,
    pub language: Option<&'a Value>,
    /// The routines and webhooks of this server, as a move compares them.
    pub automations: &'a [super::automations::Listed],
    /// The person's imported skills, as items.
    pub imported: &'a [Value],
}

#[derive(Default)]
pub struct Options {
    pub move_: bool,
    pub bot: Option<String>,
    pub bots: Option<HashSet<String>>,
    pub leaving: bool,
    pub keep: Option<String>,
}

/// The order JavaScript lists an object's keys in: those that are array indexes first, by number, then the rest as they came.
pub fn js_key_order<T>(rows: &mut [T], name: impl Fn(&T) -> &str) {
    let index = |text: &str| {
        text.parse::<u32>()
            .ok()
            .filter(|number| *number != u32::MAX && number.to_string() == text)
    };
    rows.sort_by_key(|row| index(name(row)).map_or((1, 0), |number| (0, number)));
}

fn short_hash(sha256: &str) -> String {
    let short: String = sha256.chars().take(24).collect();
    if short.is_empty() {
        EMPTY.to_owned()
    } else {
        short
    }
}

fn library_item(skill: &LibraryRow) -> Value {
    let label: String = skill.name.chars().take(200).collect();
    json!({"key": format!("library-skill:{}", skill.name), "kind": "library-skill", "label": label, "id": skill.name,
        "parts": {"text": short_hash(&skill.sha256), "state": skill.state}})
}

fn text(value: Option<&Value>) -> String {
    value.and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// `{ v: 1, appVersion, items }`: the bots and settings of this server as a move compares them. This server holds no
/// skills, logins, 1Password, saved secrets or automations, so none is listed; the route refuses where its files hold one.
pub fn summary(sources: &Sources<'_>, options: &Options) -> Value {
    let mut items: Vec<Value> = Vec::new();
    let mut carried: HashSet<String> = HashSet::new();
    for bot in sources.bots {
        let id = text(bot.get("id"));
        if options.bot.as_ref().is_some_and(|only| *only != id)
            || options
                .bots
                .as_ref()
                .is_some_and(|chosen| !chosen.contains(&id))
            || (options.leaving && bot["movedTo"]["state"] == "moved")
        {
            continue;
        }
        let back = bot["movedTo"]["back"] == true;
        let name = text(bot.get("name"));
        let own = (sources.skills)(&id);
        if options.bot.is_none()
            && !back
            && !sources.brought.contains(&id)
            && options.keep.as_deref() != Some(id.as_str())
            && unused(
                bot,
                own.len(),
                (sources.greeting_only)(&text(bot.get("threadId")), &name),
                (sources.in_room)(&id),
                options.move_ && sources.automations.iter().any(|row| row.bots.contains(&id)),
            )
        {
            continue;
        }
        carried.insert(id.clone());
        let picture = bot
            .get("avatarUrl")
            .and_then(Value::as_str)
            .map_or_else(|| EMPTY.to_owned(), |url| (sources.picture)(url));
        let mut parts = bot_parts(bot, &picture);
        if options.move_ {
            parts.extend(move_bot_parts(bot));
        }
        if options.bot.is_some() {
            for held in TEAM_HELD_PARTS {
                parts.remove(held);
            }
        }
        let mut item = json!({"key": format!("bot:{id}"), "kind": "bot", "label": bot.get("name").cloned().unwrap_or(Value::Null), "id": id, "parts": parts});
        if back {
            item["returning"] = json!(true);
        }
        items.push(item);
        for skill in &own {
            let mut item = json!({"key": format!("skill:{id}:{}", skill.name), "kind": "skill", "label": skill.name, "id": skill.name, "bot": id,
                "parts": {"text": short_hash(&skill.sha256), "on": if skill.enabled { "on" } else { "off" }}});
            if back {
                item["returning"] = json!(true);
            }
            items.push(item);
        }
    }
    if let (Some(only), true) = (&options.bot, options.move_) {
        items.extend(
            sources
                .automations
                .iter()
                .filter(|row| row.routine && row.bots == [only.as_str()])
                .map(|row| row.item.clone()),
        );
        let uses: HashSet<&str> = sources
            .bots
            .iter()
            .find(|bot| bot["id"] == only.as_str())
            .and_then(|bot| bot["assignedSkills"].as_array())
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        items.extend(
            sources
                .library
                .iter()
                .filter(|skill| uses.contains(skill.name.as_str()))
                .map(library_item),
        );
    }
    if options.bot.is_none() {
        let profile = sources.profile.unwrap_or(&Value::Null);
        items.push(json!({"key": "setting:profile", "kind": "setting", "label": "profile",
            "parts": {"name": part_hash(profile.get("name")), "email": part_hash(profile.get("email")), "about": part_hash(profile.get("aboutMe"))}}));
        items.push(
            json!({"key": "setting:language", "kind": "setting", "label": "language",
            "parts": {"value": part_hash(sources.language)}}),
        );
        if options.move_ {
            items.extend(
                sources
                    .automations
                    .iter()
                    .filter(|row| row.bots.iter().all(|bot| carried.contains(bot)))
                    .map(|row| row.item.clone()),
            );
            items.extend(sources.imported.iter().cloned());
            items.extend(sources.library.iter().map(library_item));
        }
    }
    json!({"v": 1, "appVersion": sources.app_version, "items": items})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_written_as_javascript_writes_them() {
        for (number, shown) in [
            (0.0, "0"),
            (-0.0, "0"),
            (1.0, "1"),
            (-1.0, "-1"),
            (0.5, "0.5"),
            (100.0, "100"),
            (1e21, "1e+21"),
            (1e20, "100000000000000000000"),
            (123_456_789_012_345_680_000.0, "123456789012345680000"),
            (1.2345e-7, "1.2345e-7"),
            (0.000_001, "0.000001"),
            (1e-7, "1e-7"),
            (1.5e300, "1.5e+300"),
            (5e-324, "5e-324"),
            (0.1, "0.1"),
            (0.300_000_000_000_000_04, "0.30000000000000004"),
            (9_007_199_254_740_993.0, "9007199254740992"),
            (1.797_693_134_862_315_7e308, "1.7976931348623157e+308"),
            (12345.6789, "12345.6789"),
            (2.5e-5, "0.000025"),
            (1e100, "1e+100"),
            (1.23e-18, "1.23e-18"),
        ] {
            assert_eq!(js_number(number), shown, "{number:e}");
        }
    }

    #[test]
    fn a_part_is_hashed_over_its_sorted_fields_without_the_empty_ones() {
        assert_eq!(part_hash(None), "-");
        assert_eq!(part_hash(Some(&json!({"a": "", "b": []}))), "-");
        assert_eq!(part_hash(Some(&json!(""))), "-");
        assert_eq!(
            part_hash(Some(&json!({"b": 1, "a": "x", "c": null}))),
            sha256_24(br#"{"a":"x","b":1}"#)
        );
        assert_eq!(part_hash(Some(&json!(false))), sha256_24(b"false"));
        assert_eq!(part_hash(Some(&json!(0))), sha256_24(b"0"));
        assert_eq!(
            canonical_json(&json!({"\u{1F600}": 1, "\u{FF5E}": 2})),
            "{\"\u{1F600}\":1,\"\u{FF5E}\":2}"
        );
    }

    #[test]
    fn a_picture_is_a_stored_image_by_its_plain_name() {
        assert_eq!(avatar_name("/api/attachments/a-1.png"), Some("a-1.png"));
        assert_eq!(avatar_name("/api/attachments/a-1.jpeg"), None);
        assert_eq!(avatar_name("/api/attachments/a_1.png"), None);
        assert_eq!(avatar_name("/api/attachments/.png"), None);
        assert_eq!(avatar_name("/api/attachments/a/b.png"), None);
        assert_eq!(avatar_name("/api/attachments/a.png\n"), None);
    }
}
