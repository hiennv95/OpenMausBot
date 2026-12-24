//! A person's own themes under `<data dir>/themes/<person>/`: `<id>/theme.json`, `active.json` and
//! `history.json` with the last look changes, laid out as pinned Node's `server/themes/store.ts` does.

use regex::Regex;
use serde_json::{Map, Value, json};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub const SKIN_IDS: [&str; 15] = [
    "midnight",
    "atelier",
    "foundry",
    "lagoon",
    "graphite",
    "linen",
    "dusk",
    "daylight",
    "meadow",
    "pop",
    "halloween",
    "diwali",
    "aurora",
    "classic-daylight",
    "classic-midnight",
];
const COLOR_ROLES: [&str; 31] = [
    "app",
    "panel",
    "frame",
    "raised",
    "raised-hover",
    "card",
    "inset",
    "control",
    "composer",
    "composer-ring",
    "menu",
    "menu-hover",
    "menu-active",
    "hairline",
    "edge",
    "scrollbar",
    "ink",
    "ink-secondary",
    "ink-tertiary",
    "accent",
    "accent-border",
    "accent-text",
    "accent-ink",
    "focus",
    "bubble-user",
    "bubble-user-ink",
    "success",
    "success-ink",
    "danger",
    "danger-ink",
    "warning",
];
const CHANGE_KINDS: [&str; 7] = [
    "made", "edited", "deleted", "wore", "skin", "default", "undid",
];
const RESERVED_IDS: [&str; 4] = ["active", "history", "import", "none"];
const HISTORY_LIMIT: usize = 30;
const THEMES_PER_PERSON: usize = 50;
const CSS_CHARS: usize = 100_000;
const ASSET_PREFIX: &str = "/api/theme-assets/";
pub const THEME_BODY_LIMIT: usize = CSS_CHARS * 4 + 50_000;
pub const IMPORT_BODY_LIMIT: usize = 14_680_064 * 4 + CSS_CHARS * 4 + 100_000;
pub const BODY_LIMIT: usize = 1_048_576;

static THEME_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,47}$").expect("theme id"));
static THEME_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^/api/themes/([a-z0-9][a-z0-9-]{0,47})(/duplicate|/export)?$").expect("path")
});
static ASSET_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[a-z0-9][a-z0-9_-]{0,79}\.(png|jpe?g|webp|gif|avif|svg|woff2?|ttf|otf)$")
        .expect("asset name")
});
static ASSET_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^/api/theme-assets/[a-z0-9][a-z0-9-]{0,47}/[a-z0-9][a-z0-9_-]{0,79}\.[a-z0-9]{2,5}$",
    )
    .expect("asset url")
});
static HEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6})$").expect("hex"));

/// A route's answer, and whether the person's windows load their theme again (with the skin to wear).
pub struct Reply {
    pub status: u16,
    pub body: Value,
    pub changed: Option<Option<String>>,
}

fn reply(status: u16, body: Value) -> Reply {
    Reply {
        status,
        body,
        changed: None,
    }
}

fn error(status: u16, text: impl Into<String>) -> Reply {
    reply(status, json!({ "error": text.into() }))
}

fn valid_id(id: &str) -> bool {
    THEME_ID.is_match(id) && !RESERVED_IDS.contains(&id)
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

fn js_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

fn received(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

struct Issues {
    found: Vec<String>,
}

impl Issues {
    fn add(&mut self, path: &str, message: impl AsRef<str>) {
        self.found.push(format!("{path}: {}", message.as_ref()));
    }

    fn unknown_keys(&mut self, path: &str, object: &Map<String, Value>, known: &[&str]) {
        let unknown: Vec<String> = object
            .keys()
            .filter(|key| !known.contains(&key.as_str()))
            .map(|key| format!("\"{key}\""))
            .collect();
        match unknown.len() {
            0 => (),
            1 => self.add(path, format!("Unrecognized key: {}", unknown[0])),
            _ => self.add(path, format!("Unrecognized keys: {}", unknown.join(", "))),
        }
    }
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

/// A string field: trimmed when `trim`, its length counted as JavaScript does.
fn text(
    issues: &mut Issues,
    path: &str,
    value: Option<&Value>,
    trim: bool,
    min: usize,
    max: usize,
) -> Option<String> {
    let Some(Value::String(raw)) = value else {
        issues.add(
            path,
            format!(
                "Invalid input: expected string, received {}",
                received(value)
            ),
        );
        return None;
    };
    let kept = if trim { js_trim(raw) } else { raw.as_str() };
    let length = utf16_len(kept);
    let before = issues.found.len();
    if length < min {
        issues.add(
            path,
            format!("Too small: expected string to have >={min} characters"),
        );
    }
    if length > max {
        issues.add(
            path,
            format!("Too big: expected string to have <={max} characters"),
        );
    }
    (issues.found.len() == before).then(|| kept.to_owned())
}

fn hex(issues: &mut Issues, path: &str, value: Option<&Value>) -> Option<String> {
    let kept = text(issues, path, value, true, 0, usize::MAX)?;
    if HEX.is_match(&kept) {
        Some(kept)
    } else {
        issues.add(path, "a hex colour such as #1a2b3c");
        None
    }
}

fn color(issues: &mut Issues, path: &str, value: Option<&Value>) -> Option<String> {
    let kept = text(issues, path, value, true, 1, 120)?;
    let allowed = kept
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || js_space(c) || "#(),.%/+-".contains(c));
    if !allowed {
        issues.add(path, "a CSS colour such as #1a2b3c, rgb(…) or color-mix(…)");
        return None;
    }
    let lower = kept.to_ascii_lowercase();
    if ["url", "image", "src", "attr"]
        .iter()
        .any(|word| lower.contains(word))
    {
        issues.add(path, "a colour, not a file");
        return None;
    }
    Some(kept)
}

fn object<'a>(
    issues: &mut Issues,
    path: &str,
    value: Option<&'a Value>,
) -> Option<&'a Map<String, Value>> {
    match value {
        Some(Value::Object(map)) => Some(map),
        other => {
            issues.add(
                path,
                format!(
                    "Invalid input: expected object, received {}",
                    received(other)
                ),
            );
            None
        }
    }
}

fn colors(issues: &mut Issues, path: &str, value: Option<&Value>) -> Option<Value> {
    let map = object(issues, path, value)?;
    let mut kept = Map::new();
    for (role, value) in map {
        if !COLOR_ROLES.contains(&role.as_str()) {
            issues.add(&join(path, role), "Invalid key in record");
            continue;
        }
        if let Some(value) = color(issues, &join(path, role), Some(value)) {
            kept.insert(role.clone(), Value::String(value));
        }
    }
    Some(Value::Object(kept))
}

fn variant(issues: &mut Issues, path: &str, value: Option<&Value>) -> Option<Value> {
    let map = object(issues, path, value)?;
    let mut kept = Map::new();
    for key in ["canvas", "accent"] {
        if let Some(raw) = map.get(key)
            && let Some(value) = hex(issues, &join(path, key), Some(raw))
        {
            kept.insert(key.to_owned(), Value::String(value));
        }
    }
    if let Some(raw) = map.get("colors")
        && let Some(value) = colors(issues, &join(path, "colors"), Some(raw))
    {
        kept.insert("colors".to_owned(), value);
    }
    issues.unknown_keys(path, map, &["canvas", "accent", "colors"]);
    Some(Value::Object(kept))
}

fn skin_issue() -> String {
    let options: Vec<String> = SKIN_IDS
        .iter()
        .chain(["system"].iter())
        .map(|id| format!("\"{id}\""))
        .collect();
    format!("Invalid option: expected one of {}", options.join("|"))
}

fn skin(value: &Value) -> Option<String> {
    let id = value.as_str()?;
    (SKIN_IDS.contains(&id) || id == "system").then(|| id.to_owned())
}

/// `themeFileSchema` of pinned Node: the theme as it is saved, with Node's words for what is wrong.
fn theme_file(
    issues: &mut Issues,
    path: &str,
    value: Option<&Value>,
) -> Option<Map<String, Value>> {
    let map = object(issues, path, value)?;
    let before = issues.found.len();
    let mut kept = Map::new();
    if let Some(name) = text(issues, &join(path, "name"), map.get("name"), true, 1, 60) {
        kept.insert("name".to_owned(), Value::String(name));
    }
    if let Some(raw) = map.get("skin") {
        match skin(raw) {
            Some(id) => {
                kept.insert("skin".to_owned(), Value::String(id));
            }
            None => issues.add(&join(path, "skin"), skin_issue()),
        }
    }
    for key in ["canvas", "accent"] {
        if let Some(raw) = map.get(key)
            && let Some(value) = hex(issues, &join(path, key), Some(raw))
        {
            kept.insert(key.to_owned(), Value::String(value));
        }
    }
    if let Some(raw) = map.get("colors")
        && let Some(value) = colors(issues, &join(path, "colors"), Some(raw))
    {
        kept.insert("colors".to_owned(), value);
    }
    for key in ["light", "dark"] {
        if let Some(raw) = map.get(key)
            && let Some(value) = variant(issues, &join(path, key), Some(raw))
        {
            kept.insert(key.to_owned(), value);
        }
    }
    if let Some(raw) = map.get("font")
        && let Some(font) = text(issues, &join(path, "font"), Some(raw), true, 0, 300)
    {
        if font
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || js_space(c) || "\"',.-".contains(c))
        {
            kept.insert("font".to_owned(), Value::String(font));
        } else {
            issues.add(
                &join(path, "font"),
                "a font-family list such as \"Inter Variable\", serif",
            );
        }
    }
    if let Some(raw) = map.get("css")
        && let Some(css) = text(issues, &join(path, "css"), Some(raw), false, 0, CSS_CHARS)
    {
        kept.insert("css".to_owned(), Value::String(css));
    }
    issues.unknown_keys(
        path,
        map,
        &[
            "name", "skin", "canvas", "accent", "colors", "light", "dark", "font", "css",
        ],
    );
    (issues.found.len() == before).then_some(kept)
}

fn read_theme(value: &Value) -> Option<Map<String, Value>> {
    theme_file(&mut Issues { found: Vec::new() }, "", Some(value))
}

/// The text with comments and quoted strings blanked, as Node's `codeOnly`.
fn code_only(css: &[char]) -> String {
    let mut out = String::new();
    let mut index = 0;
    while index < css.len() {
        let char = css[index];
        if char == '/' && css.get(index + 1) == Some(&'*') {
            index = find(css, &['*', '/'], index + 2).map_or(css.len(), |end| end + 1);
            out.push(' ');
        } else if char == '"' || char == '\'' {
            let mut end = index + 1;
            while end < css.len() && css[end] != char && css[end] != '\n' {
                end += if css[end] == '\\' { 2 } else { 1 };
            }
            out.push(char);
            out.extend(std::iter::repeat_n(' ', end.saturating_sub(index + 1)));
            out.push(char);
            index = end;
        } else {
            out.push(char);
        }
        index += 1;
    }
    out
}

fn find(text: &[char], needle: &[char], from: usize) -> Option<usize> {
    (from..text.len().saturating_sub(needle.len() - 1)).find(|&at| text[at..].starts_with(needle))
}

fn word(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn loads_by_name(code: &str) -> bool {
    let lower: Vec<char> = code.chars().map(|c| c.to_ascii_lowercase()).collect();
    let text: String = lower.iter().collect();
    if text.contains("image-set(") {
        return true;
    }
    ["image(", "src("].iter().any(|name| {
        let needle: Vec<char> = name.chars().collect();
        let mut from = 0;
        while let Some(at) = find(&lower, &needle, from) {
            if !word(at.checked_sub(1).map(|before| lower[before])) {
                return true;
            }
            from = at + 1;
        }
        false
    })
}

fn without_comments(css: &str) -> String {
    let mut out = String::new();
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        match rest[start + 2..].find("*/") {
            Some(end) => {
                out.push_str(&rest[..start]);
                out.push(' ');
                rest = &rest[start + 2 + end + 2..];
            }
            None => break,
        }
    }
    out.push_str(rest);
    out
}

/// Every url() argument, or None when one cannot be read cleanly, as Node's `urlTargets`.
fn url_targets(text: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = chars.iter().map(|c| c.to_ascii_lowercase()).collect();
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = find(&lower, &['u', 'r', 'l', '('], from) {
        let mut index = at + 4;
        while chars.get(index).is_some_and(|c| js_space(*c)) {
            index += 1;
        }
        let target: String;
        match chars.get(index) {
            Some(&quote) if quote == '"' || quote == '\'' => {
                let close = find(&chars, &[quote], index + 1)?;
                target = chars[index + 1..close].iter().collect();
                index = close + 1;
                while chars.get(index).is_some_and(|c| js_space(*c)) {
                    index += 1;
                }
                if chars.get(index) != Some(&')') {
                    return None;
                }
            }
            _ => {
                let close = find(&chars, &[')'], index)?;
                let raw: String = chars[index..close].iter().collect();
                let trimmed = js_trim(&raw).to_owned();
                if trimmed
                    .chars()
                    .any(|c| js_space(c) || c == '"' || c == '\'' || c == '(')
                {
                    return None;
                }
                target = trimmed;
            }
        }
        found.push(js_trim(&target).to_owned());
        from = at + 4;
    }
    Some(found)
}

fn url_allowed(target: &str) -> bool {
    target
        .get(..5)
        .is_some_and(|head| head.eq_ignore_ascii_case("data:"))
        || target.starts_with('#')
        || (ASSET_URL.is_match(target) && !target.contains(".."))
}

/// Pinned Node's `themeCssProblem`: why a theme's CSS would load a file, or None.
pub fn css_problem(css: &str) -> Option<String> {
    let chars: Vec<char> = css.chars().collect();
    let code = code_only(&chars);
    if code.to_ascii_lowercase().contains("@import") {
        return Some("@import is not allowed: themes cannot load other stylesheets.".into());
    }
    if code.contains('\\') {
        return Some("Backslash escapes are only allowed inside quoted strings.".into());
    }
    if loads_by_name(&code) {
        return Some("image-set(), image() and src() are not allowed: use url() with a theme file or a data: address.".into());
    }
    let Some(targets) = url_targets(&without_comments(css)) else {
        return Some(
            "A url() could not be read. Write url(\"/api/theme-assets/<theme>/<file>\").".into(),
        );
    };
    targets.iter().find(|target| !url_allowed(target)).map(|remote| {
        let shown = String::from_utf16_lossy(&remote.encode_utf16().take(80).collect::<Vec<u16>>());
        format!("url({shown}) is not allowed: themes load only their own files ({ASSET_PREFIX}<theme>/<file>), data: addresses or #ids, never the internet.")
    })
}

fn rehome(css: &str, from: &str, to: &str) -> String {
    css.replace(
        &format!("{ASSET_PREFIX}{from}/"),
        &format!("{ASSET_PREFIX}{to}/"),
    )
}

/// Pinned Node's `slugFor`.
pub fn slug_for(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let lower: String = name.to_lowercase().nfkd().collect();
    let mut slug = String::new();
    let mut gap = false;
    for c in lower.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if gap && !slug.is_empty() {
                slug.push('-');
            }
            gap = false;
            slug.push(c);
        } else {
            gap = true;
        }
    }
    slug.truncate(40);
    if slug.is_empty() {
        "theme".to_owned()
    } else {
        slug
    }
}

fn iso_now() -> String {
    jiff::Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%S.%3fZ")
        .to_string()
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let temp = parent.join(format!(".theme-{}", uuid::Uuid::new_v4()));
    std::fs::write(&temp, bytes)?;
    std::fs::rename(&temp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

fn look(id: Option<&str>, skin: Option<&str>) -> Value {
    let mut look = json!({ "id": id });
    if let Some(skin) = skin {
        look["skin"] = json!(skin);
    }
    look
}

fn valid_look(value: &Value) -> bool {
    let Some(map) = value.as_object() else {
        return false;
    };
    map.keys().all(|key| key == "id" || key == "skin")
        && match map.get("id") {
            Some(Value::Null) => true,
            Some(Value::String(id)) => THEME_ID.is_match(id),
            _ => false,
        }
        && map.get("skin").is_none_or(|value| skin(value).is_some())
}

fn valid_entry(entry: &Value) -> bool {
    let Some(map) = entry.as_object() else {
        return false;
    };
    let change_ok = map
        .get("change")
        .and_then(Value::as_object)
        .is_some_and(|change| {
            change
                .get("kind")
                .and_then(Value::as_str)
                .is_some_and(|kind| CHANGE_KINDS.contains(&kind))
                && change
                    .keys()
                    .all(|key| ["kind", "name", "count"].contains(&key.as_str()))
        });
    map.get("seq")
        .and_then(Value::as_u64)
        .is_some_and(|seq| seq > 0)
        && map.get("at").is_some_and(Value::is_string)
        && change_ok
        && map.get("before").is_some_and(valid_look)
        && map.get("after").is_some_and(valid_look)
        && map.get("themes").is_none_or(|themes| {
            themes.as_object().is_some_and(|themes| {
                themes.iter().all(|(id, snapshot)| {
                    THEME_ID.is_match(id)
                        && snapshot.get("assets").is_some_and(Value::is_array)
                        && snapshot
                            .get("file")
                            .is_some_and(|file| file.is_null() || read_theme(file).is_some())
                })
            })
        })
        && map
            .keys()
            .all(|key| ["seq", "at", "change", "before", "after", "themes"].contains(&key.as_str()))
}

fn seq_of(entry: &Value) -> u64 {
    entry["seq"].as_u64().unwrap_or(0)
}

/// What one change writes: themes to save, what to wear (`None`: keep), the skin, and its name.
#[derive(Default)]
struct LookWrite {
    saves: Vec<(String, Map<String, Value>)>,
    wear: Option<Option<String>>,
    skin: Option<String>,
    change: Option<Value>,
    keep: Vec<String>,
}

/// One person's themes on this workspace.
pub struct Themes {
    home: PathBuf,
}

impl Themes {
    pub fn new(data_dir: &Path, person: &str) -> Self {
        Self {
            home: data_dir.join("themes").join(person),
        }
    }

    fn folder(&self, id: &str) -> PathBuf {
        self.home.join(id)
    }

    fn read(&self, id: &str) -> Option<Map<String, Value>> {
        if !valid_id(id) {
            return None;
        }
        let bytes = std::fs::read(self.folder(id).join("theme.json")).ok()?;
        read_theme(&serde_json::from_slice(&bytes).ok()?)
    }

    fn ids(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(&self.home) else {
            return Vec::new();
        };
        let mut ids: Vec<String> = entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| valid_id(name))
            .collect();
        ids.sort();
        ids
    }

    fn assets(&self, id: &str) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.folder(id).join("assets")) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| ASSET_NAME.is_match(name))
            .collect();
        names.sort();
        names
    }

    pub fn active(&self) -> Option<String> {
        let bytes = std::fs::read(self.home.join("active.json")).ok()?;
        let value: Value = serde_json::from_slice(&bytes).ok()?;
        let id = value.get("id")?.as_str()?;
        self.read(id).map(|_| id.to_owned())
    }

    fn set_active(&self, id: Option<&str>) -> io::Result<()> {
        std::fs::create_dir_all(&self.home)?;
        write_atomic(
            &self.home.join("active.json"),
            json!({ "id": id }).to_string().as_bytes(),
        )
    }

    fn history_entries(&self) -> Vec<Value> {
        let Ok(bytes) = std::fs::read(self.home.join("history.json")) else {
            return Vec::new();
        };
        let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
            return Vec::new();
        };
        match value.as_object() {
            Some(map) if map.len() == 1 => match map.get("entries").and_then(Value::as_array) {
                Some(entries) if entries.iter().all(valid_entry) => entries.clone(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    fn append_history(
        &self,
        change: Value,
        before: Value,
        after: Value,
        themes: Map<String, Value>,
    ) -> io::Result<()> {
        let mut entries = self.history_entries();
        let seq = entries.last().map_or(0, seq_of) + 1;
        let mut entry = json!({ "seq": seq, "at": iso_now(), "change": change, "before": before, "after": after });
        if !themes.is_empty() {
            entry["themes"] = Value::Object(themes);
        }
        entries.push(entry);
        let kept = &entries[entries.len().saturating_sub(HISTORY_LIMIT)..];
        write_atomic(
            &self.home.join("history.json"),
            format!("{}\n", json!({ "entries": kept })).as_bytes(),
        )
    }

    fn save_problem(&self, id: &str, file: &Map<String, Value>) -> Option<String> {
        if !valid_id(id) {
            return Some(
                "A theme id is lowercase letters, digits and dashes, up to 48 characters.".into(),
            );
        }
        if let Some(problem) = file
            .get("css")
            .and_then(Value::as_str)
            .filter(|css| !css.is_empty())
            .and_then(css_problem)
        {
            return Some(problem);
        }
        if self.read(id).is_none() && self.ids().len() >= THEMES_PER_PERSON {
            return Some(format!(
                "You can keep up to {THEMES_PER_PERSON} themes. Delete one first."
            ));
        }
        None
    }

    fn write_theme(&self, id: &str, file: &Map<String, Value>) -> io::Result<()> {
        std::fs::create_dir_all(self.folder(id))?;
        let text = serde_json::to_string_pretty(file).map_err(io::Error::other)?;
        write_atomic(
            &self.folder(id).join("theme.json"),
            format!("{text}\n").as_bytes(),
        )
    }

    fn save(&self, id: &str, file: &Map<String, Value>) -> io::Result<Option<String>> {
        if let Some(problem) = self.save_problem(id, file) {
            return Ok(Some(problem));
        }
        self.write_theme(id, file)?;
        Ok(None)
    }

    fn name_of(&self, id: &str) -> String {
        self.read(id)
            .and_then(|file| file.get("name").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| id.to_owned())
    }

    fn change(&self, write: LookWrite) -> io::Result<Result<Option<String>, String>> {
        for (id, file) in &write.saves {
            if let Some(problem) = self.save_problem(id, file) {
                return Ok(Err(problem));
            }
        }
        if let Some(Some(wear)) = &write.wear
            && self.read(wear).is_none()
            && !write.saves.iter().any(|(id, _)| id == wear)
        {
            return Ok(Err(format!("No saved theme has the id {wear}.")));
        }
        let known = self
            .history_entries()
            .last()
            .and_then(|entry| entry["after"]["skin"].as_str().map(str::to_owned));
        let was = self.active();
        let before = look(was.as_deref(), known.as_deref());
        let mut themes = Map::new();
        for id in write
            .saves
            .iter()
            .map(|(id, _)| id)
            .chain(write.keep.iter())
        {
            let file = self.read(id).map_or(Value::Null, Value::Object);
            themes.insert(
                id.clone(),
                json!({ "file": file, "assets": self.assets(id) }),
            );
        }
        for (id, file) in &write.saves {
            self.write_theme(id, file)?;
        }
        if let Some(wear) = &write.wear {
            self.set_active(wear.as_deref())?;
        }
        let skin = write.skin.clone().or(known);
        let now = self.active();
        let after = look(now.as_deref(), skin.as_deref());
        let edited = write
            .saves
            .iter()
            .find(|(id, file)| themes[id.as_str()]["file"] != Value::Object((*file).clone()));
        let said = write.change.or_else(|| {
            if let Some((id, file)) = edited {
                let kind = if themes[id.as_str()]["file"].is_null() {
                    "made"
                } else {
                    "edited"
                };
                return Some(json!({ "kind": kind, "name": file["name"] }));
            }
            if let Some(id) = &now
                && now != was
            {
                return Some(json!({ "kind": "wore", "name": self.name_of(id) }));
            }
            if now == was && after.get("skin") == before.get("skin") {
                return None;
            }
            match write.skin.as_deref() {
                Some(skin) if skin != "system" => Some(json!({ "kind": "skin", "name": skin })),
                _ => Some(json!({ "kind": "default" })),
            }
        });
        if let Some(said) = said {
            self.append_history(said, before, after, themes)?;
        }
        Ok(Ok(write.skin))
    }

    /// The kept look changes, newest first: (index, seq, the item Node lists).
    fn history(&self) -> Vec<(u64, u64, Value)> {
        let mut entries = self.history_entries();
        entries.reverse();
        entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let mut item = json!({ "index": index + 1, "at": entry["at"] });
                for key in ["kind", "name", "count"] {
                    if let Some(value) = entry["change"].get(key) {
                        item[key] = value.clone();
                    }
                }
                (index as u64 + 1, seq_of(entry), item)
            })
            .collect()
    }

    fn restore(&self, seq: u64) -> io::Result<Result<Option<String>, String>> {
        let entries = self.history_entries();
        let (Some(first), Some(last)) = (entries.first(), entries.last()) else {
            return Ok(Err(format!(
                "Only the last {HISTORY_LIMIT} look changes are kept."
            )));
        };
        if seq + 1 < seq_of(first) || seq > seq_of(last) {
            return Ok(Err(format!(
                "Only the last {HISTORY_LIMIT} look changes are kept."
            )));
        }
        let undone: Vec<&Value> = entries.iter().filter(|entry| seq_of(entry) > seq).collect();
        if undone.is_empty() {
            return Ok(Err("That is how it looks now.".into()));
        }
        let mut themes = Map::new();
        for entry in &undone {
            if let Some(snapshots) = entry.get("themes").and_then(Value::as_object) {
                for (id, snapshot) in snapshots {
                    themes.entry(id.clone()).or_insert_with(|| snapshot.clone());
                }
            }
        }
        let target = &undone[0]["before"];
        let saves = themes
            .iter()
            .filter_map(|(id, snapshot)| {
                snapshot["file"]
                    .as_object()
                    .map(|file| (id.clone(), file.clone()))
            })
            .collect();
        let skin = target["skin"].as_str().map(str::to_owned).or_else(|| {
            undone
                .iter()
                .any(|entry| entry["before"].get("skin") != entry["after"].get("skin"))
                .then(|| "system".to_owned())
        });
        self.change(LookWrite {
            saves,
            wear: Some(target["id"].as_str().map(str::to_owned)),
            skin,
            change: Some(json!({ "kind": "undid", "count": undone.len() })),
            keep: Vec::new(),
        })
    }

    fn free_id(&self, wanted: &str) -> String {
        let base = slug_for(wanted);
        let mut id = base.clone();
        let mut n = 2;
        while self.folder(&id).exists() || RESERVED_IDS.contains(&id.as_str()) {
            id = format!("{base}-{n}");
            n += 1;
        }
        id
    }

    fn duplicate(&self, id: &str, name: &str) -> io::Result<Result<String, String>> {
        let Some(mut file) = self.read(id) else {
            return Ok(Err(format!("No saved theme has the id {id}.")));
        };
        if self.ids().len() >= THEMES_PER_PERSON {
            return Ok(Err(format!(
                "You can keep up to {THEMES_PER_PERSON} themes. Delete one first."
            )));
        }
        let copy = self.free_id(name);
        let from = self.folder(id).join("assets");
        if from.exists() {
            let to = self.folder(&copy).join("assets");
            std::fs::create_dir_all(&to)?;
            for entry in std::fs::read_dir(&from)?.flatten() {
                if entry.file_type()?.is_file() {
                    std::fs::copy(entry.path(), to.join(entry.file_name()))?;
                }
            }
        }
        file.insert("name".to_owned(), json!(name));
        if let Some(css) = file
            .get("css")
            .and_then(Value::as_str)
            .filter(|css| !css.is_empty())
        {
            let css = rehome(css, id, &copy);
            file.insert("css".to_owned(), json!(css));
        }
        Ok(match self.save(&copy, &file)? {
            Some(problem) => Err(problem),
            None => Ok(copy),
        })
    }

    pub fn remove(&self, id: &str) -> io::Result<()> {
        if !valid_id(id) {
            return Ok(());
        }
        if self.active().as_deref() == Some(id) {
            let name = self.name_of(id);
            let _ = self.change(LookWrite {
                wear: Some(None),
                keep: vec![id.to_owned()],
                change: Some(json!({ "kind": "deleted", "name": name })),
                ..LookWrite::default()
            })?;
        }
        match std::fs::remove_dir_all(self.folder(id)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    fn list(&self) -> Value {
        let themes: Vec<Value> = self
            .ids()
            .into_iter()
            .filter_map(|id| {
                let file = self.read(&id)?;
                let has_css = file.get("css").and_then(Value::as_str).is_some_and(|css| !css.is_empty());
                Some(json!({ "id": id, "name": file["name"], "hasCss": has_css, "assets": self.assets(&id) }))
            })
            .collect();
        json!({ "active": self.active(), "themes": themes })
    }
}

const ASSET_BYTES: usize = 10 * 1024 * 1024;
const THEME_BYTES: u64 = 40 * 1024 * 1024;
const ASSETS_PER_THEME: usize = 40;
const ASSET_ADDRESS_CHARS: usize = 14_680_064;

static DATA_ADDRESS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^data:[\w/+.-]+;base64,[A-Za-z0-9+/=]+$").expect("data address"));

/// `themeAssetType` of pinned Node.
pub fn asset_type(name: &str) -> Option<&'static str> {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        _ => return None,
    })
}

/// The `assets` of an exported theme as `themeExportSchema` reads them, decoded; None when out of shape.
fn import_assets(value: Option<&Value>) -> Option<Vec<(String, Vec<u8>)>> {
    use base64::Engine;
    let Some(value) = value else {
        return Some(Vec::new());
    };
    let mut files = Vec::new();
    for (name, address) in value.as_object()? {
        let address = address.as_str()?;
        if !ASSET_NAME.is_match(name)
            || address.encode_utf16().count() > ASSET_ADDRESS_CHARS
            || !DATA_ADDRESS.is_match(address)
        {
            return None;
        }
        let encoded = &address[address.find(',')? + 1..];
        let lenient = base64::engine::GeneralPurpose::new(
            &base64::alphabet::STANDARD,
            base64::engine::GeneralPurposeConfig::new()
                .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent)
                .with_decode_allow_trailing_bits(true),
        );
        let bytes = lenient
            .decode(encoded.trim_end_matches('='))
            .unwrap_or_default();
        files.push((name.clone(), bytes));
    }
    Some(files)
}

fn ftyp_brands(bytes: &[u8]) -> Option<Vec<&[u8]>> {
    if bytes.len() < 16 || &bytes[4..8] != b"ftyp" {
        return None;
    }
    let declared = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let end = bytes.len().min(declared.max(16));
    let mut brands = vec![&bytes[8..12]];
    let mut at = 16;
    while at + 4 <= end {
        brands.push(&bytes[at..at + 4]);
        at += 4;
    }
    Some(brands)
}

fn svg_document(head: &str) -> bool {
    let lower = head.to_lowercase();
    let mut i = 0;
    let space = |i: &mut usize| {
        while let Some(c) = head[*i..].chars().next() {
            if !c.is_whitespace() {
                break;
            }
            *i += c.len_utf8();
        }
    };
    let opens = |i: usize, text: &str| lower.get(i..).is_some_and(|rest| rest.starts_with(text));
    space(&mut i);
    if opens(i, "<?xml") {
        let Some(end) = head[i..].find('>') else {
            return false;
        };
        i += end + 1;
        space(&mut i);
    }
    while opens(i, "<!--") {
        let Some(end) = head[i + 4..].find("-->") else {
            return false;
        };
        i += 4 + end + 3;
        space(&mut i);
    }
    if opens(i, "<!doctype") {
        let Some(end) = head[i..].find('>') else {
            return false;
        };
        if !lower[i..i + end].starts_with("<!doctype svg") {
            return false;
        }
        i += end + 1;
        space(&mut i);
    }
    lower[i..].starts_with("<svg")
        && lower[i + 4..]
            .chars()
            .next()
            .is_some_and(|c| c == '>' || c.is_whitespace())
}

fn svg_head(bytes: &[u8]) -> String {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]).into_owned();
    head.strip_prefix('\u{feff}')
        .unwrap_or(&head)
        .trim_start()
        .to_owned()
}

/// Pinned Node's `looksLike`: a theme file's first bytes match its extension.
fn looks_like(name: &str, bytes: &[u8]) -> bool {
    let ext = name.rsplit('.').next().unwrap_or("");
    let starts = |prefix: &[u8]| bytes.starts_with(prefix);
    match ext {
        "png" => starts(&[0x89, 0x50, 0x4e, 0x47]),
        "jpg" | "jpeg" => starts(&[0xff, 0xd8, 0xff]),
        "gif" => starts(b"GIF8"),
        "webp" => starts(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
        "avif" => ftyp_brands(bytes).is_some_and(|brands| {
            brands
                .iter()
                .any(|brand| *brand == b"avif" || *brand == b"avis")
        }),
        "woff" => starts(b"wOFF"),
        "woff2" => starts(b"wOF2"),
        "ttf" => starts(&[0, 1, 0, 0]) || starts(b"true"),
        "otf" => starts(b"OTTO"),
        "svg" => svg_document(&svg_head(bytes)),
        _ => false,
    }
}

impl Themes {
    /// Pinned Node's `addAsset`.
    pub fn add_asset(
        &self,
        id: &str,
        name: &str,
        bytes: &[u8],
    ) -> io::Result<Result<String, String>> {
        let clean = name.to_lowercase();
        if self.read(id).is_none() {
            return Ok(Err(format!(
                "Save the theme {id} first, then add files to it."
            )));
        }
        if !ASSET_NAME.is_match(&clean) {
            return Ok(Err("A theme file name is lowercase letters, digits, - and _, ending in .png, .jpg, .webp, .gif, .avif, .svg, .woff2, .woff, .ttf or .otf.".into()));
        }
        if bytes.is_empty() {
            return Ok(Err("The file is empty.".into()));
        }
        if bytes.len() > ASSET_BYTES {
            return Ok(Err("A theme file may be up to 10 MB.".into()));
        }
        if !looks_like(&clean, bytes) {
            return Ok(Err(format!(
                "{clean} is not the kind of file its name says."
            )));
        }
        let folder = self.folder(id).join("assets");
        let others: Vec<String> = self
            .assets(id)
            .into_iter()
            .filter(|existing| *existing != clean)
            .collect();
        if others.len() >= ASSETS_PER_THEME {
            return Ok(Err(format!(
                "A theme holds up to {ASSETS_PER_THEME} files."
            )));
        }
        let mut kept = 0;
        for existing in &others {
            kept += std::fs::metadata(folder.join(existing))?.len();
        }
        if kept + bytes.len() as u64 > THEME_BYTES {
            return Ok(Err("A theme's files may total up to 40 MB.".into()));
        }
        std::fs::create_dir_all(&folder)?;
        write_atomic(&folder.join(&clean), bytes)?;
        Ok(Ok(format!("{ASSET_PREFIX}{id}/{clean}")))
    }

    fn export_assets(&self, id: &str) -> io::Result<Map<String, Value>> {
        use base64::Engine;
        let mut files = Map::new();
        for name in self.assets(id) {
            let bytes = std::fs::read(self.folder(id).join("assets").join(&name))?;
            let address = format!(
                "data:{};base64,{}",
                asset_type(&name).unwrap_or(""),
                base64::engine::general_purpose::STANDARD.encode(bytes)
            );
            files.insert(name, json!(address));
        }
        Ok(files)
    }

    /// A theme file to serve: its path, type, size and modification time in milliseconds.
    pub fn asset(&self, id: &str, name: &str) -> Option<(PathBuf, &'static str, u64, f64)> {
        if !valid_id(id) || !ASSET_NAME.is_match(name) {
            return None;
        }
        let path = self.folder(id).join("assets").join(name);
        let kind = asset_type(name)?;
        let metadata = std::fs::metadata(&path)
            .ok()
            .filter(|metadata| metadata.is_file())?;
        let modified = metadata
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs_f64()
            * 1000.0;
        Some((path, kind, metadata.len(), modified))
    }
}

/// JavaScript's `Number.prototype.toString(36)` for a whole number.
pub fn base36(mut value: u64) -> String {
    if value == 0 {
        return "0".into();
    }
    let mut out = Vec::new();
    while value > 0 {
        out.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(value % 36) as usize]);
        value /= 36;
    }
    out.reverse();
    String::from_utf8(out).expect("ascii")
}

fn strict_name(body: &Value) -> Option<String> {
    let map = body.as_object()?;
    if map.len() != 1 {
        return None;
    }
    let name = js_trim(map.get("name")?.as_str()?);
    (1..=60).contains(&utf16_len(name)).then(|| name.to_owned())
}

fn active_body(body: &Value) -> Option<(Option<String>, Option<String>)> {
    let map = body.as_object()?;
    if map.keys().any(|key| key != "id" && key != "skin") {
        return None;
    }
    let id = match map.get("id")? {
        Value::Null => None,
        Value::String(id) if THEME_ID.is_match(id) => Some(id.clone()),
        _ => return None,
    };
    let skin = match map.get("skin") {
        None => None,
        Some(value) => Some(skin(value)?),
    };
    Some((id, skin))
}

fn history_index(body: &Value) -> Option<u64> {
    let map = body.as_object()?;
    if map.len() != 1 {
        return None;
    }
    let index = map.get("index")?.as_f64()?;
    (index > 0.0 && index.fract() == 0.0).then_some(index as u64)
}

fn ok() -> Value {
    json!({ "ok": true })
}

/// Whether `path` is one of the theme routes this module answers.
pub fn owns(path: &str) -> bool {
    path == "/api/themes" || path.starts_with("/api/themes/")
}

/// The largest body a theme route reads.
pub fn body_limit(method: &str, path: &str) -> usize {
    match (method, path) {
        ("POST", "/api/themes/import") => IMPORT_BODY_LIMIT,
        ("PUT", path)
            if THEME_PATH
                .captures(path)
                .is_some_and(|found| found.get(2).is_none()) =>
        {
            THEME_BODY_LIMIT
        }
        _ => BODY_LIMIT,
    }
}

/// Pinned Node's `createThemeRoutes` for one person; `body` is the parsed request body.
pub fn handle(themes: &Themes, method: &str, path: &str, body: &Value) -> io::Result<Reply> {
    if path == "/api/themes" && method == "GET" {
        return Ok(reply(200, themes.list()));
    }
    if path == "/api/themes/active" {
        if method == "GET" {
            let id = themes.active();
            let theme = id
                .as_deref()
                .and_then(|id| themes.read(id))
                .map_or(Value::Null, Value::Object);
            return Ok(reply(200, json!({ "id": id, "theme": theme })));
        }
        if method != "PUT" {
            return Ok(error(405, "GET or PUT"));
        }
        let Some((id, skin)) = active_body(body) else {
            return Ok(error(400, "id must be a saved theme's id or null"));
        };
        return Ok(
            match themes.change(LookWrite {
                wear: Some(id),
                skin,
                ..LookWrite::default()
            })? {
                Err(refusal) => error(404, refusal),
                Ok(skin) => Reply {
                    status: 200,
                    body: ok(),
                    changed: Some(skin),
                },
            },
        );
    }
    if path == "/api/themes/history" {
        let items = themes.history();
        if method == "GET" {
            let listed: Vec<Value> = items.into_iter().map(|(_, _, item)| item).collect();
            return Ok(reply(200, json!({ "items": listed })));
        }
        if method != "POST" {
            return Ok(error(405, "GET or POST"));
        }
        let target =
            history_index(body).and_then(|index| items.iter().find(|item| item.0 == index));
        let Some((_, seq, _)) = target else {
            return Ok(error(400, "index must be one of the changes listed."));
        };
        return Ok(match themes.restore(*seq)? {
            Err(refusal) => error(409, refusal),
            Ok(skin) => Reply {
                status: 200,
                body: ok(),
                changed: Some(skin),
            },
        });
    }
    if path == "/api/themes/import" && method == "POST" {
        let parsed = body.as_object().filter(|map| {
            map.get("mausbotTheme").and_then(Value::as_f64) == Some(1.0)
                && map
                    .get("id")
                    .is_none_or(|id| id.as_str().is_some_and(|id| THEME_ID.is_match(id)))
                && map
                    .keys()
                    .all(|key| ["mausbotTheme", "id", "theme", "assets"].contains(&key.as_str()))
        });
        let theme = parsed.and_then(|map| map.get("theme")).and_then(read_theme);
        let (Some(map), Some(theme)) = (parsed, theme) else {
            return Ok(error(400, "This is not a MausBot theme file."));
        };
        let Some(files) = import_assets(map.get("assets")) else {
            return Ok(error(400, "This is not a MausBot theme file."));
        };
        let from = map.get("id").and_then(Value::as_str);
        let id = themes.free_id(from.unwrap_or_else(|| theme["name"].as_str().unwrap_or("")));
        let mut theme = theme;
        if let Some(from) = from
            && let Some(css) = theme
                .get("css")
                .and_then(Value::as_str)
                .filter(|css| !css.is_empty())
        {
            let css = rehome(css, from, &id);
            theme.insert("css".to_owned(), json!(css));
        }
        if let Some(problem) = themes.save(&id, &theme)? {
            return Ok(error(400, problem));
        }
        for (name, bytes) in files {
            if let Err(refusal) = themes.add_asset(&id, &name, &bytes)? {
                themes.remove(&id)?;
                return Ok(error(400, refusal));
            }
        }
        return Ok(reply(200, json!({ "id": id })));
    }
    let Some(found) = THEME_PATH.captures(path) else {
        return Ok(error(404, "No such theme route."));
    };
    let id = &found[1];
    match (found.get(2).map(|tail| tail.as_str()), method) {
        (Some("/export"), "GET") => {
            let Some(theme) = themes.read(id) else {
                return Ok(error(404, "No such theme."));
            };
            let mut export = json!({ "mausbotTheme": 1, "id": id, "theme": theme });
            let files = themes.export_assets(id)?;
            if !files.is_empty() {
                export["assets"] = Value::Object(files);
            }
            return Ok(reply(200, export));
        }
        (Some("/duplicate"), "POST") => {
            let Some(name) = strict_name(body) else {
                return Ok(error(400, "name is required"));
            };
            return Ok(match themes.duplicate(id, &name)? {
                Err(refusal) => error(400, refusal),
                Ok(copy) => reply(200, json!({ "id": copy })),
            });
        }
        (Some(_), _) => return Ok(error(405, "Method not allowed.")),
        (None, _) => (),
    }
    match method {
        "GET" => Ok(match themes.read(id) {
            Some(theme) => reply(200, json!({ "id": id, "theme": theme })),
            None => error(404, "No such theme."),
        }),
        "PUT" => {
            let mut issues = Issues { found: Vec::new() };
            let file = match body.as_object() {
                Some(map) => {
                    let file = theme_file(&mut issues, "theme", map.get("theme"));
                    issues.unknown_keys("", map, &["theme"]);
                    file
                }
                None => {
                    issues.add(
                        "",
                        format!(
                            "Invalid input: expected object, received {}",
                            received(Some(body))
                        ),
                    );
                    None
                }
            };
            let Some(file) = file.filter(|_| issues.found.is_empty()) else {
                return Ok(error(400, issues.found.join("; ")));
            };
            match themes.change(LookWrite {
                saves: vec![(id.to_owned(), file)],
                ..LookWrite::default()
            })? {
                Err(refusal) => Ok(error(400, refusal)),
                Ok(_) => Ok(Reply {
                    status: 200,
                    body: ok(),
                    changed: (themes.active().as_deref() == Some(id)).then_some(None),
                }),
            }
        }
        "PATCH" => {
            let name = strict_name(body);
            let theme = themes.read(id);
            let (Some(name), Some(mut theme)) = (name.clone(), theme) else {
                return Ok(if name.is_some() {
                    error(404, "No such theme.")
                } else {
                    error(400, "name is required")
                });
            };
            theme.insert("name".to_owned(), json!(name));
            Ok(match themes.save(id, &theme)? {
                Some(problem) => error(400, problem),
                None => reply(200, ok()),
            })
        }
        "DELETE" => {
            let was_active = themes.active().as_deref() == Some(id);
            themes.remove(id)?;
            Ok(Reply {
                status: 200,
                body: ok(),
                changed: was_active.then_some(None),
            })
        }
        _ => Ok(error(405, "Method not allowed.")),
    }
}
