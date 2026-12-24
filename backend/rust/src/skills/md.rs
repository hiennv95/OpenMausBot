//! `shared/skill-md.ts` of pinned Node: SKILL.md frontmatter, names and the review scan.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;

use crate::data::js_slice;
use crate::js_data::{is_whitespace, trim};

pub const SKILL_NAME_MAX: usize = 64;
pub const DESCRIPTION_MAX: usize = 1024;
pub const SKILL_FILE_MAX_BYTES: u64 = 256 * 1024;

/// Security: the name is the traversal gate, so no dot, slash or `..` can name a skill folder.
pub fn is_skill_name(name: &str) -> bool {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[a-z0-9]+(?:-[a-z0-9]+)*\z").expect("skill name"));
    !name.is_empty() && name.len() <= SKILL_NAME_MAX && NAME.is_match(name)
}

pub fn is_truthy_flag(raw: Option<&str>) -> bool {
    matches!(
        trim(raw.unwrap_or_default()).to_lowercase().as_str(),
        "true" | "yes" | "1"
    )
}

fn unquote(raw: &str) -> String {
    let value = trim(raw);
    let chars: Vec<char> = value.chars().collect();
    if chars.len() >= 2 {
        let last = chars.len() - 1;
        if chars[0] == '"' && chars[last] == '"' {
            let mut out = String::new();
            let mut i = 1;
            while i < last {
                let c = chars[i];
                if c == '\\' && i + 1 < last {
                    let next = chars[i + 1];
                    if matches!(next, '"' | '\\' | 'n') {
                        out.push(if next == 'n' { '\n' } else { next });
                        i += 2;
                        continue;
                    }
                }
                out.push(c);
                i += 1;
            }
            return out;
        }
        if chars[0] == '\'' && chars[last] == '\'' {
            return chars[1..last].iter().collect::<String>().replace("''", "'");
        }
    }
    value.to_owned()
}

pub struct Frontmatter {
    pub fields: BTreeMap<String, String>,
    pub body: String,
}

/// `readSkillFrontmatter`: single-line `key: value` fields, keys lowercased.
pub fn read_frontmatter(raw: &str) -> Option<Frontmatter> {
    static BLOCK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?s)\A---\r?\n(.*?)\r?\n---\r?\n?(.*)\z").expect("frontmatter block")
    });
    static FIELD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A([A-Za-z][A-Za-z0-9_-]*):\s*([^\r\n\u{2028}\u{2029}]*)\z")
            .expect("frontmatter field")
    });
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let found = BLOCK.captures(raw)?;
    let mut fields = BTreeMap::new();
    for line in found[1].split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(kv) = FIELD.captures(line) {
            fields.insert(kv[1].to_lowercase(), unquote(&kv[2]));
        }
    }
    Some(Frontmatter {
        fields,
        body: found.get(2).map_or("", |body| body.as_str()).to_owned(),
    })
}

pub struct ParsedSkill {
    pub name: String,
    pub description: String,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    pub disable_model_invocation: bool,
    /// `parseSkillTags`: browsing tags, None when there are none.
    pub tags: Option<Vec<String>>,
}

/// `parseSkillTags`.
pub fn parse_skill_tags(raw: Option<&str>) -> Option<Vec<String>> {
    static TAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[a-z0-9][a-z0-9-]{0,23}\z").expect("tag"));
    let mut tags: Vec<String> = Vec::new();
    for tag in raw.filter(|raw| !raw.is_empty())?.split(',') {
        let tag = tag.trim().to_lowercase();
        if TAG.is_match(&tag) && !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    tags.truncate(8);
    (!tags.is_empty()).then_some(tags)
}

/// `parseSkillMd`.
pub fn parse_skill_md(raw: &str) -> Result<ParsedSkill, String> {
    let Some(frontmatter) = read_frontmatter(raw) else {
        return Err("SKILL.md has no YAML frontmatter (--- block) at the top".into());
    };
    let name = frontmatter.fields.get("name").cloned().unwrap_or_default();
    let description = frontmatter
        .fields
        .get("description")
        .cloned()
        .unwrap_or_default();
    if !is_skill_name(&name) {
        return Err(format!(
            "frontmatter name {} is not a valid skill name (lowercase, hyphens, max {SKILL_NAME_MAX})",
            serde_json::to_string(&name).unwrap_or_default()
        ));
    }
    if description.is_empty() || crate::data::js_len(&description) > DESCRIPTION_MAX {
        return Err(format!(
            "frontmatter description is required and must be at most {DESCRIPTION_MAX} characters"
        ));
    }
    let optional = |key: &str| {
        frontmatter
            .fields
            .get(key)
            .filter(|value| !value.is_empty())
            .cloned()
    };
    Ok(ParsedSkill {
        license: optional("license"),
        compatibility: optional("compatibility"),
        name,
        description,
        tags: parse_skill_tags(frontmatter.fields.get("tags").map(String::as_str)),
        disable_model_invocation: is_truthy_flag(
            frontmatter
                .fields
                .get("disable-model-invocation")
                .map(String::as_str),
        ),
    })
}

/// `disableModelInvocationFromSkillMd`.
pub fn disables_model_invocation(text: Option<&str>) -> bool {
    text.is_some_and(|text| parse_skill_md(text).is_ok_and(|skill| skill.disable_model_invocation))
}

/// The description a skill without one shows: its frontmatter's, else its first paragraph.
pub fn described(text: &str, frontmatter: Option<&Frontmatter>) -> String {
    static PARAGRAPH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\r?\n\s*\r?\n").expect("paragraph break"));
    let given = frontmatter
        .and_then(|fm| fm.fields.get("description"))
        .filter(|text| !text.is_empty());
    if let Some(given) = given {
        return js_slice(given, DESCRIPTION_MAX);
    }
    let body = frontmatter.map_or(text, |fm| fm.body.as_str());
    let first = PARAGRAPH.split(trim(body)).next().unwrap_or_default();
    let mut out = String::new();
    let mut gap = false;
    for ch in first.chars() {
        if is_whitespace(ch) {
            gap = true;
            continue;
        }
        if gap {
            out.push(' ');
        }
        gap = false;
        out.push(ch);
    }
    if gap {
        out.push(' ');
    }
    js_slice(&out, DESCRIPTION_MAX)
}

/// `scanSkillText`: the static red flags a reviewer is shown.
pub fn scan_skill_text(text: &str) -> Vec<&'static str> {
    static BLOB: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[A-Za-z0-9+/]{120,}={0,2}|[A-Za-z0-9+/]{60,}={0,2}\r?\n[A-Za-z0-9+/]+={0,2}(?:\r?\n|\z)")
            .expect("base64 pattern")
    });
    static DOWNLOAD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?-u:\b)(?:curl|wget)(?-u:\b)[^\n]{0,200}\|\s*(?:ba|z|da)?sh(?-u:\b)")
            .expect("download pattern")
    });
    let hidden = |c: char| matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{feff}');
    [
        BLOB.is_match(text).then_some("base64-blob"),
        DOWNLOAD.is_match(text).then_some("curl-pipe-sh"),
        text.contains(hidden).then_some("invisible-unicode"),
    ]
    .into_iter()
    .flatten()
    .collect()
}
