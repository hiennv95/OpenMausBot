use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::HashSet;

pub const ANNOUNCEMENTS_PATH: &str = "/api/announcements";
pub const ANNOUNCEMENTS_URL: &str = "https://raw.githubusercontent.com/milind-soni/OpenMausBot/main/announcements/announcements.json";
pub const RELEASES_URL: &str =
    "https://raw.githubusercontent.com/milind-soni/OpenMausBot/main/announcements/releases.json";
pub const PROMPTS_URL: &str =
    "https://raw.githubusercontent.com/milind-soni/OpenMausBot/main/announcements/prompts.json";
pub const ANNOUNCEMENT_IMAGE_PREFIX: &str =
    "https://raw.githubusercontent.com/milind-soni/OpenMausBot/main/announcements/";
pub const ANNOUNCEMENTS_DISABLE_ENV: &str = "OMB_DISABLE_ANNOUNCEMENTS";
pub const UPGRADE_PROMPTS_ENV: &str = "OMB_UPGRADE_PROMPTS";
pub const REMOTE_FILE_TTL_MS: i64 = 3_600_000;
pub const REMOTE_FILE_RETRY_MS: i64 = 300_000;
pub const REMOTE_FILE_FETCH_TIMEOUT_MS: u64 = 10_000;
pub const REMOTE_FILE_FIRST_WAIT_MS: u64 = 3_000;
pub const ANNOUNCEMENTS_MAX_BYTES: usize = 65_536;
pub const PROMPTS_MAX_BYTES: usize = 16_384;
pub const RELEASES_MAX_BYTES: usize = 131_072;
pub const MAX_CARDS: usize = 20;
pub const MAX_RELEASES: usize = 20;
pub const MAX_LOCALES: usize = 16;

const KINDS: [&str; 3] = ["sponsor", "product", "tip"];
const PLACES: [&str; 5] = [
    "api_keys",
    "ai_engines",
    "connected_apps",
    "new_bot",
    "my_cloud",
];
const MARKS: [&str; 9] = [
    "claude",
    "codex",
    "grok",
    "kimi",
    "modelgo",
    "greenference",
    "deepseek",
    "copilot",
    "kiro",
];
const PLATFORMS: [&str; 5] = ["mac", "windows", "linux", "ios", "android"];
const SURFACES: [&str; 3] = ["desktop", "cloud", "server"];
const PLANS: [&str; 3] = ["none", "cloud", "team"];
const PEOPLE: [&str; 2] = ["new", "existing"];
const CONDITIONS: [&str; 3] = ["no_api_key", "one_bot_only", "no_routine"];
const LOCALES: [&str; 19] = [
    "en", "de", "es", "fr", "hi", "id", "ja", "pt-br", "zh", "zh-tw", "uk", "vi", "tr", "pl", "ru",
    "it", "ko", "th", "fa",
];
const AUDIENCE_KEYS: [&str; 8] = [
    "minVersion",
    "maxVersion",
    "platforms",
    "surfaces",
    "plans",
    "people",
    "languages",
    "when",
];
pub const PROMPT_NAMES: [&str; 2] = ["upgrade-cards", "cloud-popup"];
const FUTURE_TOLERANCE_MS: i64 = 86_400_000;

fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

fn forbidden(value: &str, body: bool) -> bool {
    value.chars().any(|c| {
        let n = c as u32;
        (if body {
            n <= 0x9 || (0xb..=0x1f).contains(&n)
        } else {
            n <= 0x1f
        }) || (0x7f..=0x9f).contains(&n)
            || (0x200b..=0x200f).contains(&n)
            || (0x202a..=0x202e).contains(&n)
            || (0x2060..=0x2069).contains(&n)
            || n == 0xfeff
    })
}

fn is_digits(value: &str, min: usize, max: usize) -> bool {
    value.len() >= min && value.len() <= max && value.bytes().all(|b| b.is_ascii_digit())
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// Milliseconds for an ISO date or datetime, or `None` when it is not one.
pub fn date_parse_ms(value: &str) -> Option<i64> {
    let (date, time, offset_min) = if let Some((date, rest)) = value.split_once('T') {
        let (time, offset) = if let Some(stripped) = rest.strip_suffix('Z') {
            (stripped, 0)
        } else if rest.len() >= 6 {
            let (time, sign, hours, mins) = (
                &rest[..rest.len() - 6],
                &rest[rest.len() - 6..rest.len() - 5],
                &rest[rest.len() - 5..rest.len() - 3],
                &rest[rest.len() - 2..],
            );
            if (sign != "+" && sign != "-") || &rest[rest.len() - 3..rest.len() - 2] != ":" {
                return None;
            }
            if !is_digits(hours, 2, 2) || !is_digits(mins, 2, 2) {
                return None;
            }
            let total = hours.parse::<i64>().ok()? * 60 + mins.parse::<i64>().ok()?;
            if total > 14 * 60 {
                return None;
            }
            (time, if sign == "+" { total } else { -total })
        } else {
            return None;
        };
        (date, time, offset)
    } else {
        (value, "", 0)
    };
    let mut date_parts = date.split('-');
    let year: i64 = date_parts
        .next()
        .filter(|v| is_digits(v, 4, 4))?
        .parse()
        .ok()?;
    let month: i64 = date_parts
        .next()
        .filter(|v| is_digits(v, 2, 2))?
        .parse()
        .ok()?;
    let day: i64 = date_parts
        .next()
        .filter(|v| is_digits(v, 2, 2))?
        .parse()
        .ok()?;
    if date_parts.next().is_some() || !(1..=12).contains(&month) {
        return None;
    }
    let days_in_month = [
        31,
        if leap(year) { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ][(month - 1) as usize];
    if day < 1 || day > days_in_month {
        return None;
    }
    let (hour, minute, second, millis) = if time.is_empty() {
        (0, 0, 0, 0)
    } else {
        let (main, frac) = match time.split_once('.') {
            Some((main, frac)) => {
                if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                (main, frac)
            }
            None => (time, ""),
        };
        let mut parts = main.split(':');
        let hour: i64 = parts.next().filter(|v| is_digits(v, 2, 2))?.parse().ok()?;
        let minute: i64 = parts.next().filter(|v| is_digits(v, 2, 2))?.parse().ok()?;
        let second: i64 = match parts.next() {
            Some(v) => v.parse().ok().filter(|_| is_digits(v, 2, 2))?,
            None => 0,
        };
        if parts.next().is_some() || hour > 23 || minute > 59 || second > 59 {
            return None;
        }
        let millis = format!("{:0<3}", frac).get(..3)?.parse::<i64>().ok()?;
        (hour, minute, second, millis)
    };
    Some(
        days_from_civil(year, month, day) * 86_400_000
            + hour * 3_600_000
            + minute * 60_000
            + second * 1_000
            + millis
            - offset_min * 60_000,
    )
}

fn iso_datetime_ms(value: &str) -> Option<i64> {
    if !value.contains('T')
        || !(value.ends_with('Z')
            || value.len() >= 6 && {
                let tail = &value[value.len() - 6..];
                tail.starts_with('+') || tail.starts_with('-')
            })
    {
        return None;
    }
    date_parse_ms(value)
}

pub fn is_https_url(value: &str) -> bool {
    if utf16_len(value) > 500 || value.chars().any(|c| c.is_whitespace()) || forbidden(value, false)
    {
        return false;
    }
    let Some(rest) = value.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = authority
        .rsplit_once(':')
        .map(|(host, port)| {
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return "";
            }
            host
        })
        .unwrap_or(authority);
    host.contains('.') && !host.ends_with('.') && !host.starts_with('.')
}

pub fn is_announcement_image_url(value: &str) -> bool {
    if !is_https_url(value) {
        return false;
    }
    let Some(rest) = value.strip_prefix(ANNOUNCEMENT_IMAGE_PREFIX) else {
        return false;
    };
    let valid_path = !rest.is_empty()
        && rest
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && rest.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'/' | b'-')
        })
        && (rest.ends_with(".png")
            || rest.ends_with(".jpg")
            || rest.ends_with(".jpeg")
            || rest.ends_with(".webp"));
    valid_path
        && !rest
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
}

pub fn compare_versions(a: &str, b: &str) -> Option<i32> {
    fn parts(value: &str) -> Option<[i64; 3]> {
        let main = value.trim().split(['-', '+']).next()?;
        let mut split = main.split('.');
        let mut out = [0; 3];
        for part in &mut out {
            let piece = split.next()?;
            if !is_digits(piece, 1, 6) {
                return None;
            }
            *part = piece.parse().ok()?;
        }
        if split.next().is_some() {
            return None;
        }
        Some(out)
    }
    let left = parts(a)?;
    let right = parts(b)?;
    for i in 0..3 {
        if left[i] != right[i] {
            return Some(if left[i] < right[i] { -1 } else { 1 });
        }
    }
    Some(0)
}

fn valid_text(value: &Value, max: usize, body: bool, strict: bool) -> bool {
    fn one(value: &Value, max: usize, body: bool) -> bool {
        let Some(text) = value.as_str() else {
            return false;
        };
        !text.is_empty()
            && utf16_len(text) <= max
            && !forbidden(text, body)
            && (!body || text.split('\n').count() <= 3)
            && text.trim() == text
    }
    if value.is_string() {
        return one(value, max, body);
    }
    let Some(map) = value.as_object() else {
        return false;
    };
    !map.is_empty()
        && map.len() <= MAX_LOCALES
        && map.contains_key("en")
        && map.iter().all(|(key, entry)| {
            let key_ok = if strict {
                LOCALES.contains(&key.as_str())
            } else {
                // ^[a-z]{2,3}(?:-[a-z0-9]{2,8})?$
                let mut parts = key.splitn(2, '-');
                let lang = parts.next().unwrap_or("");
                let lang_ok =
                    (2..=3).contains(&lang.len()) && lang.bytes().all(|b| b.is_ascii_lowercase());
                let region_ok = match parts.next() {
                    None => true,
                    Some(region) => {
                        (2..=8).contains(&region.len())
                            && region
                                .bytes()
                                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                    }
                };
                lang_ok && region_ok
            };
            key_ok && one(entry, max, body)
        })
}

fn valid_action(value: &Value) -> bool {
    let Some(map) = value.as_object() else {
        return false;
    };
    if map.len() != 1 {
        return false;
    }
    if let Some(url) = map.get("open_url") {
        return url.as_str().is_some_and(is_https_url);
    }
    if let Some(place) = map.get("open") {
        return place.as_str().is_some_and(|p| PLACES.contains(&p));
    }
    false
}

fn parse_image(value: &Value, strict: bool) -> Option<Value> {
    let map = value.as_object()?;
    if let Some(mark) = map.get("mark") {
        if map.len() == 1 && mark.as_str().is_some_and(|m| MARKS.contains(&m)) {
            return Some(json!({ "mark": mark }));
        }
        return None;
    }
    let url = map.get("url")?.as_str()?;
    if !is_announcement_image_url(url) {
        return None;
    }
    let mut out = Map::new();
    out.insert("url".into(), json!(url));
    if let Some(alt) = map.get("alt") {
        if !valid_text(alt, 120, false, strict) {
            return None;
        }
        out.insert("alt".into(), alt.clone());
    }
    if map.keys().any(|k| k != "url" && k != "alt") && strict {
        return None;
    }
    Some(Value::Object(out))
}

fn valid_string_list(
    value: &Value,
    strict: bool,
    allowed: Option<&[&str]>,
    max_items: usize,
) -> bool {
    let Some(items) = value.as_array() else {
        return false;
    };
    !items.is_empty()
        && items.len() <= max_items
        && items.iter().all(|item| {
            let Some(text) = item.as_str() else {
                return false;
            };
            if strict {
                allowed.is_none_or(|list| list.contains(&text))
            } else {
                utf16_len(text) <= 40
            }
        })
}

fn valid_audience(value: &Value, strict: bool) -> bool {
    let Some(map) = value.as_object() else {
        return false;
    };
    if strict && map.keys().any(|k| !AUDIENCE_KEYS.contains(&k.as_str())) {
        return false;
    }
    for (key, entry) in map {
        let ok = match key.as_str() {
            "minVersion" | "maxVersion" => entry.as_str().is_some_and(|text| {
                if strict {
                    let mut parts = text.split('.');
                    (0..3).all(|_| parts.next().is_some_and(|p| is_digits(p, 1, 6)))
                        && parts.next().is_none()
                } else {
                    utf16_len(text) <= 40
                }
            }),
            "platforms" => {
                valid_string_list(entry, strict, Some(&PLATFORMS), if strict { 5 } else { 40 })
            }
            "surfaces" => {
                valid_string_list(entry, strict, Some(&SURFACES), if strict { 3 } else { 40 })
            }
            "plans" => valid_string_list(entry, strict, Some(&PLANS), if strict { 3 } else { 40 }),
            "languages" => {
                valid_string_list(entry, strict, Some(&LOCALES), if strict { 19 } else { 40 })
            }
            "when" => valid_string_list(
                entry,
                strict,
                Some(&CONDITIONS),
                if strict { 3 } else { 40 },
            ),
            "people" => {
                if strict {
                    entry.as_str().is_some_and(|p| PEOPLE.contains(&p))
                } else {
                    entry.as_str().is_some_and(|p| utf16_len(p) <= 40)
                }
            }
            _ => true, // an install keeps a key it does not know
        };
        if !ok {
            return false;
        }
    }
    true
}

fn parse_button(value: &Value, strict: bool) -> Option<Value> {
    let map = value.as_object()?;
    if strict && map.keys().any(|k| k != "label" && k != "action") {
        return None;
    }
    let label = map.get("label")?;
    if !valid_text(label, 24, false, strict) {
        return None;
    }
    let action = map.get("action")?;
    if !valid_action(action) {
        return None;
    }
    Some(json!({ "label": label, "action": action }))
}

/// One card, or why it was skipped.
pub fn parse_announcement_card(value: &Value, strict: bool) -> Result<Value, String> {
    let err = |field: &str, message: &str| format!("card.{field}: {message}");
    let map = value
        .as_object()
        .ok_or_else(|| "card: not an object".to_string())?;
    if strict
        && map.keys().any(|k| {
            ![
                "id",
                "kind",
                "label",
                "title",
                "body",
                "image",
                "primary",
                "secondary",
                "starts",
                "ends",
                "audience",
            ]
            .contains(&k.as_str())
        })
    {
        return Err(err("card", "unknown key"));
    }
    let id = map
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| err("id", "not a string"))?;
    let id_ok = (3..=40).contains(&utf16_len(id))
        && id
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !id_ok {
        return Err(err("id", "invalid id"));
    }
    let kind = map.get("kind").and_then(Value::as_str).unwrap_or("");
    if !KINDS.contains(&kind) {
        return Err(err("kind", "unknown kind"));
    }
    if let Some(label) = map.get("label")
        && !valid_text(label, 16, false, strict)
    {
        return Err(err("label", "invalid text"));
    }
    let title = map.get("title").ok_or_else(|| err("title", "required"))?;
    if !valid_text(title, 60, false, strict) {
        return Err(err("title", "invalid text"));
    }
    let body = map.get("body").ok_or_else(|| err("body", "required"))?;
    if !valid_text(body, 240, true, strict) {
        return Err(err("body", "invalid text"));
    }
    let primary = map
        .get("primary")
        .and_then(|v| parse_button(v, strict))
        .ok_or_else(|| err("primary", "invalid button"))?;
    let secondary = match map.get("secondary") {
        None => None,
        Some(v) => Some(parse_button(v, strict).ok_or_else(|| err("secondary", "invalid button"))?),
    };
    let ends = map.get("ends").and_then(Value::as_str).unwrap_or("");
    let ends_ms = iso_datetime_ms(ends).ok_or_else(|| err("ends", "not a datetime"))?;
    let starts_ms = match map.get("starts") {
        None => None,
        Some(v) => Some(
            v.as_str()
                .and_then(iso_datetime_ms)
                .ok_or_else(|| err("starts", "not a datetime"))?,
        ),
    };
    if starts_ms.is_some_and(|starts| starts >= ends_ms) {
        return Err("card: ends must be after starts".into());
    }
    if let Some(audience) = map.get("audience")
        && !valid_audience(audience, strict)
    {
        return Err(err("audience", "invalid audience"));
    }
    let mut out = Map::new();
    out.insert("id".into(), json!(id));
    out.insert("kind".into(), json!(kind));
    if let Some(label) = map.get("label") {
        out.insert("label".into(), label.clone());
    }
    out.insert("title".into(), title.clone());
    out.insert("body".into(), body.clone());
    if let Some(image) = map.get("image") {
        match parse_image(image, strict) {
            Some(picture) => {
                out.insert("image".into(), picture);
            }
            None if strict => return Err(err("image", "invalid image")),
            None => {}
        }
    }
    out.insert("primary".into(), primary);
    if let Some(button) = secondary {
        out.insert("secondary".into(), button);
    }
    if let Some(starts) = map.get("starts") {
        out.insert("starts".into(), starts.clone());
    }
    out.insert("ends".into(), json!(ends));
    if let Some(audience) = map.get("audience") {
        out.insert("audience".into(), audience.clone());
    }
    Ok(Value::Object(out))
}

#[derive(Debug, Clone, PartialEq)]
pub struct AnnouncementFeed {
    pub updated_at: String,
    pub cards: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedFeed<T> {
    pub value: T,
    pub skipped: Vec<String>,
}

fn feed_outer(value: &Value, strict: bool, now_ms: i64) -> Result<(String, Vec<Value>), String> {
    let map = value
        .as_object()
        .ok_or_else(|| "feed: not an object".to_string())?;
    if strict
        && map
            .keys()
            .any(|k| !["$schema", "version", "updatedAt", "cards"].contains(&k.as_str()))
    {
        return Err("feed: unknown key".into());
    }
    if let Some(schema) = map.get("$schema")
        && !(schema.as_str().is_some_and(|s| utf16_len(s) <= 200))
    {
        return Err("$schema: invalid".into());
    }
    if map.get("version").and_then(Value::as_i64) != Some(1) {
        return Err("version: expected 1".into());
    }
    let updated_at = map
        .get("updatedAt")
        .and_then(Value::as_str)
        .ok_or_else(|| "updatedAt: required".to_string())?;
    let updated_ms =
        iso_datetime_ms(updated_at).ok_or_else(|| "updatedAt: not a datetime".to_string())?;
    if updated_ms > now_ms + FUTURE_TOLERANCE_MS {
        return Err("updatedAt: updatedAt is in the future".into());
    }
    let cards = map
        .get("cards")
        .and_then(Value::as_array)
        .ok_or_else(|| "cards: not a list".to_string())?;
    if strict && cards.len() > MAX_CARDS {
        return Err("cards: too many cards".into());
    }
    Ok((updated_at.to_string(), cards.clone()))
}

/// The whole announcements file, leniently unless `strict`.
pub fn parse_announcement_feed(
    value: &Value,
    strict: bool,
    now_ms: i64,
) -> Result<ParsedFeed<AnnouncementFeed>, String> {
    let (updated_at, raw_cards) = feed_outer(value, strict, now_ms)?;
    let mut cards = Vec::new();
    let mut skipped = Vec::new();
    let mut ids = HashSet::new();
    for (index, raw) in raw_cards.iter().take(MAX_CARDS).enumerate() {
        let problem = match parse_announcement_card(raw, strict) {
            Ok(card) => {
                let id = card
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if ids.contains(&id) {
                    Some(format!("card: the id {id} is used twice"))
                } else {
                    ids.insert(id);
                    cards.push(card);
                    None
                }
            }
            Err(error) => Some(error),
        };
        if let Some(problem) = problem {
            if strict {
                return Err(format!("cards.{index} {problem}"));
            }
            skipped.push(format!("cards.{index} {problem}"));
        }
    }
    Ok(ParsedFeed {
        value: AnnouncementFeed { updated_at, cards },
        skipped,
    })
}

/// Cards whose time has not passed, as a server hands them to its pages.
pub fn live_cards(cards: &[Value], now_ms: i64) -> Vec<Value> {
    cards
        .iter()
        .filter(|card| {
            card.get("ends")
                .and_then(Value::as_str)
                .and_then(iso_datetime_ms)
                .is_some_and(|ends| ends > now_ms)
        })
        .cloned()
        .collect()
}

/// A text in `locale`, or its language without the region, or English.
pub fn localized(value: &Value, locale: &str) -> String {
    if let Some(text) = value.as_str() {
        return text.to_string();
    }
    let Some(map) = value.as_object() else {
        return String::new();
    };
    let tag = locale.to_lowercase();
    let language = tag.split('-').next().unwrap_or("");
    map.get(&tag)
        .or_else(|| map.get(language))
        .or_else(|| map.get("en"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptsFlag {
    pub updated_at: String,
    pub off: Vec<String>,
}

/// The prompts file as published, or why it is refused.
pub fn parse_prompts_flag(value: &Value) -> Result<ParsedFeed<PromptsFlag>, String> {
    let Some(map) = value.as_object() else {
        return Err("not an object".into());
    };
    let updated_at = map.get("updatedAt").and_then(Value::as_str).unwrap_or("");
    if date_parse_ms(updated_at).is_none() {
        return Err("updatedAt is not a date".into());
    }
    let Some(raw_off) = map.get("off").and_then(Value::as_array) else {
        return Err("off is not a list".into());
    };
    let mut skipped = Vec::new();
    let mut off: Vec<String> = Vec::new();
    for entry in raw_off {
        if entry
            .as_str()
            .is_some_and(|name| PROMPT_NAMES.contains(&name))
        {
            let name = entry.as_str().unwrap().to_string();
            if !off.contains(&name) {
                off.push(name);
            }
        } else {
            skipped.push(format!(
                "off entry {}",
                serde_json::to_string(entry).unwrap()
            ));
        }
    }
    Ok(ParsedFeed {
        value: PromptsFlag {
            updated_at: updated_at.to_string(),
            off,
        },
        skipped,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptSwitches {
    pub upgrade_cards: bool,
    pub cloud_popup: bool,
}

pub fn prompt_switches(
    flag: &PromptsFlag,
    disabled: bool,
    upgrade_prompts_env: Option<&str>,
) -> PromptSwitches {
    let stopped = disabled || upgrade_prompts_env.is_some_and(|v| v.trim().to_lowercase() == "off");
    let off: &[String] = if stopped { &[] } else { &flag.off };
    let has = |name: &str| stopped || off.iter().any(|entry| entry == name);
    PromptSwitches {
        upgrade_cards: !has("upgrade-cards"),
        cloud_popup: !has("cloud-popup"),
    }
}

pub fn announcements_disabled(env_value: Option<&str>) -> bool {
    env_value == Some("1")
}

fn release_line_ok(line: &str) -> bool {
    if forbidden(line, false) || line.trim() != line {
        return false;
    }
    // Words outside `code` runs.
    let mut words = String::new();
    let mut rest = line;
    loop {
        match rest.find('`') {
            None => {
                words.push_str(rest);
                break;
            }
            Some(start) => {
                words.push_str(&rest[..start]);
                words.push(' ');
                match rest[start + 1..].find('`') {
                    Some(end) if end > 0 => {
                        rest = &rest[start + 1 + end + 1..];
                    }
                    _ => break,
                }
            }
        }
    }
    let lower = words.to_lowercase();
    !words.contains(['<', '>'])
        && !words.contains("](")
        && !words.contains("://")
        && !lower.contains("javascript:")
        && !lower.contains("vbscript:")
        && !words.contains("![")
        && !(words.contains('[') && words.contains("]("))
}

fn release_line(value: &Value, max: usize) -> bool {
    value
        .as_str()
        .is_some_and(|line| !line.is_empty() && utf16_len(line) <= max && release_line_ok(line))
}

pub fn parse_release(value: &Value, strict: bool) -> Result<Value, String> {
    let err = |field: &str, message: &str| format!("release.{field}: {message}");
    let map = value
        .as_object()
        .ok_or_else(|| "release: not an object".to_string())?;
    if strict
        && map
            .keys()
            .any(|k| !["version", "date", "sections"].contains(&k.as_str()))
    {
        return Err(err("release", "unknown key"));
    }
    let version = map.get("version").and_then(Value::as_str).unwrap_or("");
    let version_ok = {
        let mut parts = version.split('.');
        (0..3).all(|_| parts.next().is_some_and(|p| is_digits(p, 1, 6))) && parts.next().is_none()
    };
    if !version_ok {
        return Err(err("version", "invalid version"));
    }
    let date = map.get("date").and_then(Value::as_str).unwrap_or("");
    if iso_datetime_ms(date).is_none() {
        return Err(err("date", "not a datetime"));
    }
    let Some(sections) = map.get("sections").and_then(Value::as_array) else {
        return Err(err("sections", "not a list"));
    };
    if sections.is_empty() || sections.len() > 16 {
        return Err(err("sections", "invalid sections"));
    }
    let mut out_sections = Vec::new();
    for section in sections {
        let Some(section) = section.as_object() else {
            return Err(err("sections", "invalid section"));
        };
        if strict && section.keys().any(|k| k != "title" && k != "items") {
            return Err(err("sections", "unknown key"));
        }
        let title = section
            .get("title")
            .ok_or_else(|| err("sections.title", "required"))?;
        if !release_line(title, 60) {
            return Err(err("sections.title", "invalid line"));
        }
        let Some(items) = section.get("items").and_then(Value::as_array) else {
            return Err(err("sections.items", "not a list"));
        };
        if items.is_empty() || items.len() > 40 || !items.iter().all(|item| release_line(item, 600))
        {
            return Err(err("sections.items", "invalid line"));
        }
        out_sections.push(json!({ "title": title, "items": items }));
    }
    Ok(json!({ "version": version, "date": date, "sections": out_sections }))
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReleaseFeed {
    pub updated_at: String,
    pub releases: Vec<Value>,
}

/// The whole releases file, leniently unless `strict`.
pub fn parse_release_feed(
    value: &Value,
    strict: bool,
    now_ms: i64,
) -> Result<ParsedFeed<ReleaseFeed>, String> {
    let map = value
        .as_object()
        .ok_or_else(|| "releases: not an object".to_string())?;
    if strict
        && map
            .keys()
            .any(|k| !["$schema", "version", "updatedAt", "releases"].contains(&k.as_str()))
    {
        return Err("releases: unknown key".into());
    }
    if let Some(schema) = map.get("$schema")
        && !schema.as_str().is_some_and(|s| utf16_len(s) <= 200)
    {
        return Err("$schema: invalid".into());
    }
    if map.get("version").and_then(Value::as_i64) != Some(1) {
        return Err("version: expected 1".into());
    }
    let updated_at = map
        .get("updatedAt")
        .and_then(Value::as_str)
        .ok_or_else(|| "updatedAt: required".to_string())?;
    let updated_ms =
        iso_datetime_ms(updated_at).ok_or_else(|| "updatedAt: not a datetime".to_string())?;
    if updated_ms > now_ms + FUTURE_TOLERANCE_MS {
        return Err("updatedAt: updatedAt is in the future".into());
    }
    let raw = map
        .get("releases")
        .and_then(Value::as_array)
        .ok_or_else(|| "releases: not a list".to_string())?;
    if strict && raw.len() > MAX_RELEASES {
        return Err("releases: too many releases".into());
    }
    let mut releases: Vec<Value> = Vec::new();
    let mut skipped = Vec::new();
    for (index, entry) in raw.iter().enumerate() {
        let parsed = parse_release(entry, strict);
        let problem = match &parsed {
            Ok(release) => {
                let version = release.get("version").and_then(Value::as_str).unwrap_or("");
                if releases
                    .iter()
                    .any(|kept| kept.get("version").and_then(Value::as_str) == Some(version))
                {
                    Some(format!("release: {version} is listed twice"))
                } else if strict
                    && releases.last().is_some_and(|previous| {
                        let previous = previous
                            .get("version")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        compare_versions(version, previous).unwrap_or(0) >= 0
                    })
                {
                    Some(format!(
                        "release: {version} is not older than the one above it; newest first"
                    ))
                } else {
                    None
                }
            }
            Err(error) => Some(error.clone()),
        };
        if let Some(problem) = problem {
            if strict {
                return Err(format!("releases.{index} {problem}"));
            }
            skipped.push(format!("releases.{index} {problem}"));
            continue;
        }
        if let Ok(release) = parsed {
            releases.push(release);
        }
    }
    releases.sort_by(|a, b| {
        let (a, b) = (
            a.get("version").and_then(Value::as_str).unwrap_or(""),
            b.get("version").and_then(Value::as_str).unwrap_or(""),
        );
        compare_versions(b, a).unwrap_or(0).cmp(&0)
    });
    releases.truncate(MAX_RELEASES);
    Ok(ParsedFeed {
        value: ReleaseFeed {
            updated_at: updated_at.to_string(),
            releases,
        },
        skipped,
    })
}

/// Inputs for one `GET /api/announcements`, from the stores' current copies.
#[derive(Debug, Clone, PartialEq)]
pub struct AnnouncementsState {
    pub disabled: bool,
    pub feed: AnnouncementFeed,
    pub releases: Vec<Value>,
    pub prompts: PromptSwitches,
    pub now_ms: i64,
}

/// The route's answer, or `None` for PASS (another route may answer).
pub fn announcements_route(
    method: &str,
    path: &str,
    state: &AnnouncementsState,
) -> Option<(u16, Value)> {
    if path != ANNOUNCEMENTS_PATH {
        return None;
    }
    if method != "GET" {
        return Some((405, json!({ "error": "Use GET." })));
    }
    let cards = if state.disabled {
        Vec::new()
    } else {
        live_cards(&state.feed.cards, state.now_ms)
    };
    if state.disabled {
        return Some((200, json!({ "cards": cards, "disabled": true })));
    }
    Some((
        200,
        json!({
            "cards": cards,
            "updatedAt": state.feed.updated_at,
            "releases": state.releases,
            "prompts": state.prompts,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_796_119_200_000; // Date.parse("2026-12-01T10:00:00Z")

    fn card(id: &str) -> Value {
        json!({
            "id": id, "kind": "product", "title": "Title", "body": "Body.",
            "primary": { "label": "Open", "action": { "open_url": "https://example.com/" } },
            "ends": "2026-12-31T00:00:00Z"
        })
    }

    fn feed(cards: Value) -> Value {
        json!({ "version": 1, "updatedAt": "2026-12-01T09:00:00Z", "cards": cards })
    }

    #[test]
    fn now_constant_matches_node() {
        assert_eq!(date_parse_ms("2026-12-01T10:00:00Z"), Some(NOW));
    }

    #[test]
    fn route_pass_405_and_disabled_body() {
        // server/announcements/feed.test.ts: GET /api/announcements
        let state = AnnouncementsState {
            disabled: true,
            feed: AnnouncementFeed {
                updated_at: "2026-11-01T00:00:00Z".into(),
                cards: vec![card("bundled-card")],
            },
            releases: vec![],
            prompts: PromptSwitches {
                upgrade_cards: true,
                cloud_popup: true,
            },
            now_ms: NOW,
        };
        assert_eq!(announcements_route("GET", "/api/other", &state), None);
        assert_eq!(
            announcements_route("GET", ANNOUNCEMENTS_PATH, &state),
            Some((200, json!({ "cards": [], "disabled": true })))
        );
        assert_eq!(
            announcements_route("POST", ANNOUNCEMENTS_PATH, &state),
            Some((405, json!({ "error": "Use GET." })))
        );
    }

    #[test]
    fn route_enabled_body() {
        let parsed = parse_announcement_feed(
            &feed(json!([card("good"), {
                "id": "over", "kind": "product", "title": "Title", "body": "Body.",
                "primary": { "label": "Open", "action": { "open_url": "https://example.com/" } },
                "ends": "2026-11-30T00:00:00Z"
            }])),
            false,
            NOW,
        )
        .unwrap();
        let state = AnnouncementsState {
            disabled: false,
            feed: parsed.value,
            releases: vec![json!({ "version": "0.1.2" })],
            prompts: PromptSwitches {
                upgrade_cards: false,
                cloud_popup: true,
            },
            now_ms: NOW,
        };
        let (status, body) = announcements_route("GET", ANNOUNCEMENTS_PATH, &state).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body["updatedAt"], json!("2026-12-01T09:00:00Z"));
        assert_eq!(
            body["cards"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["id"].clone())
                .collect::<Vec<_>>(),
            vec![json!("good")]
        );
        assert_eq!(body["releases"], json!([{ "version": "0.1.2" }]));
        assert_eq!(
            body["prompts"],
            json!({ "upgradeCards": false, "cloudPopup": true })
        );
        assert!(body.get("disabled").is_none());
    }

    #[test]
    fn feed_skips_bad_duplicate_and_expired_keeps_good() {
        // shared/announcements.test.ts + feed.test.ts skipping vectors
        let mut bad = card("bad");
        bad["primary"] = json!({ "label": "Go", "action": { "run": "x" } });
        let mut survey = card("bad-kind");
        survey["kind"] = json!("survey");
        let parsed = parse_announcement_feed(
            &feed(json!([card("good-one"), bad, card("good-one"), survey])),
            false,
            NOW,
        )
        .unwrap();
        assert_eq!(parsed.value.cards.len(), 1);
        assert_eq!(parsed.skipped.len(), 3);
        assert!(parsed.skipped[0].starts_with("cards.1 "));
        assert!(parse_announcement_feed(&feed(json!([card("x-y"), {
            "id": "bad-kind", "kind": "survey", "title": "T", "body": "B.",
            "primary": { "label": "Go", "action": { "open": "api_keys" } }, "ends": "2026-12-31T00:00:00Z"
        }])), true, NOW).is_err());
    }

    #[test]
    fn feed_outer_and_limits() {
        assert!(parse_announcement_feed(&feed(json!([])), false, NOW).is_ok());
        let mut v2 = feed(json!([]));
        v2["version"] = json!(2);
        assert!(
            parse_announcement_feed(&v2, false, NOW).is_err(),
            "a later format"
        );
        assert!(
            parse_announcement_feed(&json!({ "version": 1, "cards": [] }), false, NOW).is_err()
        );
        let mut future = feed(json!([]));
        future["updatedAt"] = json!("2026-12-05T00:00:00Z");
        assert!(
            parse_announcement_feed(&future, false, NOW).is_err(),
            "updatedAt in the future"
        );
        let many: Vec<Value> = (0..MAX_CARDS + 5)
            .map(|i| card(&format!("card-{i}")))
            .collect();
        let parsed = parse_announcement_feed(&feed(json!(many)), false, NOW).unwrap();
        assert_eq!(parsed.value.cards.len(), MAX_CARDS);
        let many: Vec<Value> = (0..MAX_CARDS + 5)
            .map(|i| card(&format!("card-{i}")))
            .collect();
        assert!(parse_announcement_feed(&feed(json!(many)), true, NOW).is_err());
    }

    #[test]
    fn card_vectors() {
        // shared/announcements.test.ts "a card"
        let base = |extra: Value| {
            let mut value = card("tip-one");
            for (key, entry) in extra.as_object().unwrap() {
                value[key] = entry.clone();
            }
            value
        };
        assert!(parse_announcement_card(&base(json!({ "ends": null })), false).is_err());
        assert!(
            parse_announcement_card(&base(json!({ "starts": "2027-01-01T00:00:00Z" })), false)
                .is_err()
        );
        assert!(
            parse_announcement_card(&base(json!({ "starts": "2026-12-02T00:00:00Z" })), false)
                .is_ok()
        );
        for id in ["Tip", "a", "tip one", "-tip", "tip_one"] {
            assert!(
                parse_announcement_card(&base(json!({ "id": id })), false).is_err(),
                "{id}"
            );
        }
        assert!(parse_announcement_card(&base(json!({ "title": "x".repeat(61) })), false).is_err());
        assert!(parse_announcement_card(&base(json!({ "body": "1\n2\n3\n4" })), false).is_err());
        assert!(parse_announcement_card(&base(json!({ "title": " padded" })), false).is_err());
        assert!(
            parse_announcement_card(&base(json!({ "title": { "de": "Nur Deutsch" } })), false)
                .is_err()
        );
        for action in [
            json!({ "open_url": "http://example.com" }),
            json!({ "open_url": "https://user:pass@example.com" }),
            json!({ "open": "billing" }),
            json!({ "open_url": "https://example.com", "open": "api_keys" }),
            json!({}),
        ] {
            let mut value = card("tip-one");
            value["primary"] = json!({ "label": "Go", "action": action });
            assert!(parse_announcement_card(&value, false).is_err());
        }
        let mut later = card("tip-one");
        later["layout"] = json!("wide");
        let parsed = parse_announcement_card(&later, false).unwrap();
        assert!(parsed.get("layout").is_none());
        assert!(parse_announcement_card(&later, true).is_err());
        let mut bad_image = card("tip-one");
        bad_image["image"] = json!({ "url": "https://example.com/tracker.png" });
        assert!(
            parse_announcement_card(&bad_image, false)
                .unwrap()
                .get("image")
                .is_none()
        );
        let mut mark = card("tip-one");
        mark["image"] = json!({ "mark": "modelgo" });
        assert_eq!(
            parse_announcement_card(&mark, false).unwrap()["image"],
            json!({ "mark": "modelgo" })
        );
    }

    #[test]
    fn urls_images_versions_and_localized() {
        assert!(is_https_url("https://github.com/milind-soni/OpenMausBot"));
        for bad in [
            "https://localhost/x",
            "https:// spaced.com",
            "ftp://a.com",
            "//a.com",
        ] {
            assert!(!is_https_url(bad), "{bad}");
        }
        assert!(is_announcement_image_url(&format!(
            "{ANNOUNCEMENT_IMAGE_PREFIX}images/phone.png"
        )));
        for bad in [
            format!("{ANNOUNCEMENT_IMAGE_PREFIX}../secret.png"),
            format!("{ANNOUNCEMENT_IMAGE_PREFIX}images/x.svg"),
            "https://example.com/x.png".to_string(),
            format!("{ANNOUNCEMENT_IMAGE_PREFIX}images/x.png?track=1"),
        ] {
            assert!(!is_announcement_image_url(&bad), "{bad}");
        }
        let text = json!({ "en": "Hello", "de": "Hallo", "pt-br": "Olá" });
        assert_eq!(localized(&text, "de"), "Hallo");
        assert_eq!(localized(&text, "pt-BR"), "Olá");
        assert_eq!(localized(&text, "de-at"), "Hallo");
        assert_eq!(localized(&text, "ja"), "Hello");
        assert_eq!(compare_versions("0.1.2", "0.1.10"), Some(-1));
        assert_eq!(compare_versions("1.0.0", "1.0.0"), Some(0));
        assert_eq!(compare_versions("x", "1.0.0"), None);
    }

    #[test]
    fn prompts_vectors() {
        // server/announcements/prompts.test.ts
        let parsed = parse_prompts_flag(&json!({
            "updatedAt": "2026-12-09T00:00:00Z",
            "off": ["cloud-popup", "cloud-popup", "something-new", 7],
            "later": true
        }))
        .unwrap();
        assert_eq!(parsed.value.off, vec!["cloud-popup".to_string()]);
        assert_eq!(
            parsed.skipped,
            vec!["off entry \"something-new\"", "off entry 7"]
        );
        for broken in [
            json!(null),
            json!([]),
            json!("off"),
            json!({ "off": [] }),
            json!({ "updatedAt": "soon", "off": [] }),
            json!({ "updatedAt": "2026-12-09T00:00:00Z" }),
            json!({ "updatedAt": "2026-12-09T00:00:00Z", "off": "cloud-popup" }),
        ] {
            assert!(parse_prompts_flag(&broken).is_err(), "{broken}");
        }
        assert_eq!(PROMPT_NAMES, ["upgrade-cards", "cloud-popup"]);
        assert_eq!(
            PROMPTS_URL,
            "https://raw.githubusercontent.com/milind-soni/OpenMausBot/main/announcements/prompts.json"
        );
        let on = PromptsFlag {
            updated_at: "2026-12-01T00:00:00Z".into(),
            off: vec![],
        };
        assert_eq!(
            prompt_switches(&on, false, None),
            PromptSwitches {
                upgrade_cards: true,
                cloud_popup: true
            }
        );
        for env in [Some("off"), Some(" OFF ")] {
            assert_eq!(
                prompt_switches(&on, false, env),
                PromptSwitches {
                    upgrade_cards: false,
                    cloud_popup: false
                }
            );
        }
        assert_eq!(
            prompt_switches(&on, true, None),
            PromptSwitches {
                upgrade_cards: false,
                cloud_popup: false
            }
        );
        assert_eq!(
            prompt_switches(&on, false, Some("on")),
            PromptSwitches {
                upgrade_cards: true,
                cloud_popup: true
            }
        );
        let some_off = PromptsFlag {
            updated_at: "2026-12-01T00:00:00Z".into(),
            off: vec!["upgrade-cards".into()],
        };
        assert_eq!(
            prompt_switches(&some_off, false, None),
            PromptSwitches {
                upgrade_cards: false,
                cloud_popup: true
            }
        );
        assert!(announcements_disabled(Some("1")));
        assert!(!announcements_disabled(Some("0")));
    }

    #[test]
    fn releases_vectors() {
        // server/announcements/release-notes.test.ts
        let release = |version: &str, items: Value| {
            json!({ "version": version, "date": "2026-11-30T00:00:00Z",
                    "sections": [{ "title": "Fixes", "items": items }] })
        };
        let feed = |releases: Value| json!({ "version": 1, "updatedAt": "2026-12-01T09:00:00Z", "releases": releases });
        let parsed = parse_release_feed(
            &feed(json!([
                release("0.1.1", json!(["**Faster.** Much."])),
                release("0.1.2", json!(["New."]))
            ])),
            false,
            NOW,
        )
        .unwrap();
        let versions: Vec<&str> = parsed
            .value
            .releases
            .iter()
            .map(|entry| entry["version"].as_str().unwrap())
            .collect();
        assert_eq!(versions, ["0.1.2", "0.1.1"], "newest first");
        let hostile = parse_release_feed(
            &feed(json!([
                release("0.1.9", json!(["<img src=x onerror=alert(1)>"])),
                release("0.1.8", json!(["Fine."]))
            ])),
            false,
            NOW,
        )
        .unwrap();
        assert_eq!(hostile.value.releases.len(), 1);
        assert_eq!(hostile.value.releases[0]["version"], json!("0.1.8"));
        assert!(hostile.skipped[0].starts_with("releases.0 "));
        let duplicate = parse_release_feed(
            &feed(json!([
                release("0.1.8", json!(["Fine."])),
                release("0.1.8", json!(["Again."]))
            ])),
            false,
            NOW,
        )
        .unwrap();
        assert_eq!(duplicate.value.releases.len(), 1);
        assert_eq!(duplicate.skipped.len(), 1);
        assert!(
            parse_release_feed(
                &feed(json!([release("0.1.8", json!(["Fine."]))])),
                true,
                NOW
            )
            .is_ok()
        );
        assert!(
            parse_release_feed(
                &feed(json!([
                    release("0.1.8", json!(["Fine."])),
                    release("0.1.9", json!(["Newer below."]))
                ])),
                true,
                NOW,
            )
            .is_err(),
            "strict refuses out-of-order"
        );
    }
}
