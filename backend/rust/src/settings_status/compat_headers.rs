use super::trim;
use crate::template_privacy::{holds_credential, secret_name};
use axum::http::HeaderName;
use regex::Regex;
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fmt;
use std::sync::LazyLock;

const MAX_HEADERS: usize = 32;
const PROTECTED: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "content-type",
    "content-length",
    "host",
    "connection",
    "keep-alive",
    "transfer-encoding",
    "te",
    "trailer",
    "upgrade",
    "cookie",
    "set-cookie",
    "origin",
    "referer",
    "accept-encoding",
];
const VARIABLES: &[&str] = &["threadId", "botId", "turnId", "providerInstanceId"];
static PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{([A-Za-z_][A-Za-z0-9_]*)\}").expect("header variable pattern"));

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Workspace<'a> {
    #[serde(borrow)]
    openai_compat: Option<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Compat<'a> {
    #[serde(borrow)]
    custom_headers: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct StoredHeaders<'a> {
    enabled: bool,
    #[serde(borrow, default = "empty_headers")]
    headers: &'a RawValue,
}

fn empty_headers() -> &'static RawValue {
    serde_json::from_str("[]").expect("empty header array")
}

fn normalized_entries(raw: &RawValue) -> Option<Vec<Value>> {
    if raw.get().starts_with('[') {
        let entries: Vec<Value> = serde_json::from_str(raw.get()).ok()?;
        return (entries.len() <= MAX_HEADERS).then_some(entries);
    }
    let mut entries = serde_json::Deserializer::from_str(raw.get())
        .deserialize_map(LegacyMap)
        .ok()?;
    // JSON object property order in JavaScript puts canonical array indices first.
    entries.sort_by_key(|(name, _)| {
        name.parse::<u32>()
            .ok()
            .filter(|index| index.to_string() == *name)
            .unwrap_or(u32::MAX)
    });
    Some(
        entries
            .into_iter()
            .map(|(name, value)| json!({ "name": name, "value": value }))
            .collect(),
    )
}

struct LegacyMap;

impl<'de> Visitor<'de> for LegacyMap {
    type Value = Vec<(String, Value)>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a legacy custom header map")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut entries: Self::Value = Vec::new();
        while let Some((name, value)) = map.next_entry()? {
            if let Some((_, existing_value)) = entries.iter_mut().find(|(key, _)| *key == name) {
                *existing_value = value;
            } else {
                if entries.len() == MAX_HEADERS {
                    return Err(de::Error::custom("too many custom headers"));
                }
                entries.push((name, value));
            }
        }
        Ok(entries)
    }
}

fn header(entry: Value, seen: &mut HashSet<HeaderName>) -> Option<Value> {
    let name = trim(entry.get("name")?.as_str()?);
    if name.len() > 128 {
        return None;
    }
    let normalized = HeaderName::from_bytes(name.as_bytes()).ok()?;
    if PROTECTED.contains(&normalized.as_str()) || !seen.insert(normalized) {
        return None;
    }
    let raw = entry.get("value")?.as_str()?;
    if raw.chars().any(|c| c > '\u{ff}' || c.is_control()) {
        return None;
    }
    let value = trim(raw);
    let length = value.chars().take(2_049).count();
    if !(1..=2_048).contains(&length) {
        return None;
    }
    let mut has_placeholder = false;
    for capture in PLACEHOLDER.captures_iter(value) {
        if !VARIABLES.contains(&&capture[1]) {
            return None;
        }
        has_placeholder = true;
    }
    let required = entry.get("required").map_or(Some(true), Value::as_bool)?;
    let marked_secret = entry.get("secret").map_or(Some(false), Value::as_bool)?;
    let secret = marked_secret || secret_name(name) || holds_credential(value);
    if secret && !has_placeholder && length < 8 {
        return None;
    }
    let mut result =
        json!({ "name": name, "configured": true, "required": required, "secret": secret });
    if !secret {
        result["value"] = json!(value);
    }
    Some(result)
}

pub(super) fn summary(document: &str) -> Option<Value> {
    let workspace: Workspace<'_> = serde_json::from_str(document).ok()?;
    let compat: Compat<'_> = serde_json::from_str(workspace.openai_compat?.get()).ok()?;
    let stored: StoredHeaders<'_> = serde_json::from_str(compat.custom_headers?.get()).ok()?;
    let mut seen = HashSet::new();
    let headers = normalized_entries(stored.headers)?
        .into_iter()
        .map(|entry| header(entry, &mut seen))
        .collect::<Option<Vec<_>>>()?;
    Some(json!({ "enabled": stored.enabled, "headers": headers }))
}
