//! `GET /api/brand` of pinned Node's `server/brand.ts`: a white-label `brand.json` is applied only with the
//! `whitelabel` entitlement, which this server never has, so it always wears the default brand and says why.

use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

/// `brandFile()` of pinned Node: `OMB_BRAND_FILE`, else `brand.json` in the data folder.
pub fn brand_file(data_dir: &Path, configured: Option<&str>) -> PathBuf {
    match configured.filter(|value| !value.is_empty()) {
        Some(file) => PathBuf::from(file),
        None => data_dir.join("brand.json"),
    }
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn received(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// The first problem `brandSchema` of pinned Node reports, as `(path, message)`.
fn first_issue(raw: &Value) -> Option<(String, String)> {
    let Some(map) = raw.as_object() else {
        return Some((
            String::new(),
            format!("Invalid input: expected object, received {}", received(raw)),
        ));
    };
    let string = |key: &str| -> Result<Option<&str>, (String, String)> {
        match map.get(key) {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text)),
            Some(other) => Err((
                key.to_owned(),
                format!(
                    "Invalid input: expected string, received {}",
                    received(other)
                ),
            )),
        }
    };
    let check = || -> Result<(), (String, String)> {
        match string("name")? {
            None => {
                return Err((
                    "name".into(),
                    "Invalid input: expected string, received undefined".into(),
                ));
            }
            Some(name) => {
                let length = utf16_len(name.trim());
                if length < 1 {
                    return Err(("name".into(), "name must not be empty".into()));
                }
                if length > 40 {
                    return Err(("name".into(), "name must be 40 characters or fewer".into()));
                }
            }
        }
        if let Some(tagline) = string("tagline")?
            && utf16_len(tagline.trim()) > 120
        {
            return Err((
                "tagline".into(),
                "tagline must be 120 characters or fewer".into(),
            ));
        }
        if let Some(accent) = string("accent")?
            && !(accent.len() == 7
                && accent.starts_with('#')
                && accent[1..].bytes().all(|byte| byte.is_ascii_hexdigit()))
        {
            return Err((
                "accent".into(),
                "accent must be a 6-digit hex colour such as #C2510A".into(),
            ));
        }
        for (key, max, what) in [
            (
                "logo",
                300_000,
                "inline a small SVG or link an https:// image",
            ),
            ("supportUrl", 0, ""),
            ("favicon", 120_000, "a 64px PNG or a small SVG"),
        ] {
            let Some(value) = string(key)? else {
                continue;
            };
            if key == "supportUrl" {
                if url::Url::parse(value).is_err() {
                    return Err((key.into(), "Invalid URL".into()));
                }
                if !value.starts_with("https://") {
                    return Err((key.into(), "supportUrl must be an https:// URL".into()));
                }
                continue;
            }
            if utf16_len(value) > max {
                return Err((
                    key.into(),
                    format!("{key} must be under {max} characters ({what})"),
                ));
            }
            if !value.starts_with("data:image/") && !value.starts_with("https://") {
                return Err((
                    key.into(),
                    format!("{key} must be a data:image/... URI or an https:// URL"),
                ));
            }
        }
        let known = ["name", "tagline", "accent", "logo", "supportUrl", "favicon"];
        let unknown: Vec<String> = map
            .keys()
            .filter(|key| !known.contains(&key.as_str()))
            .map(|key| format!("\"{key}\""))
            .collect();
        match unknown.len() {
            0 => Ok(()),
            1 => Err((String::new(), format!("Unrecognized key: {}", unknown[0]))),
            _ => Err((
                String::new(),
                format!("Unrecognized keys: {}", unknown.join(", ")),
            )),
        }
    };
    check().err()
}

/// `loadBrand()` of pinned Node without the `whitelabel` entitlement.
pub fn brand_status(file: &Path) -> Value {
    let shown = file.display().to_string();
    let fallback = |notice: Option<String>| {
        let mut body = Map::new();
        body.insert("brand".into(), json!({ "name": "OpenMausBot" }));
        body.insert("source".into(), json!("default"));
        body.insert("file".into(), json!(shown));
        if let Some(notice) = notice {
            body.insert("notice".into(), json!(notice));
        }
        Value::Object(body)
    };
    if !file.exists() {
        return fallback(None);
    }
    let raw = match std::fs::read(file)
        .map_err(|error| error.to_string())
        .and_then(|bytes| {
            crate::json_input::from_slice::<Value>(&bytes).map_err(|error| error.to_string())
        }) {
        Ok(raw) => raw,
        Err(error) => {
            return fallback(Some(format!(
                "{shown} is not valid JSON ({error}); using the default brand"
            )));
        }
    };
    if let Some((path, message)) = first_issue(&raw) {
        let at = if path.is_empty() {
            String::new()
        } else {
            format!("{path}: ")
        };
        return fallback(Some(format!(
            "{shown}: {at}{message}; using the default brand"
        )));
    }
    fallback(Some(format!(
        "{shown} found but this server is not licensed for whitelabel; using the default brand"
    )))
}
