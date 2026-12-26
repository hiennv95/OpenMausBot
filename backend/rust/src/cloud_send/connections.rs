//! The fingerprints of the credentials in the settings that a move checks (`POST /api/cloud-send/verify-secrets`):
//! pinned Node's `connectionFingerprints` (server/cloud-connections.ts). The ids are also those of its `listConnections`.

use super::audience::js_trim;
use super::changes::address_here;
use super::manifest::canonical_json;
use hmac::{Hmac, Mac};
use serde_json::{Map, Value};
use sha2::Sha256;

const KEYED: [&str; 6] = [
    "openai",
    "openrouter",
    "mistral",
    "cerebras",
    "greenference",
    "modelgo",
];
const KEYED_URL: [&str; 3] = ["xai", "groq", "meta"];

fn quoted(text: &str) -> String {
    Value::String(text.to_owned()).to_string()
}

fn fingerprint(nonce: &str, canonical: &str) -> Option<Value> {
    let mut mac = Hmac::<Sha256>::new_from_slice(nonce.as_bytes()).ok()?;
    mac.update(canonical.as_bytes());
    let hex: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Some(Value::String(hex))
}

/// A saved text as Node reads it: `Ok(None)` where absent or empty, `Err` where it is no text.
fn text<'a>(entry: &'a Value, name: &str) -> Result<Option<&'a str>, ()> {
    match entry.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(()),
    }
}

/// The setting's fingerprints, or `None` where this server cannot say what Node would: a server, a key or a text of a kind it does
/// not read the way Node does.
///
/// `mcp`: what each valid server of `mcpServers` keeps secret, by name.
pub fn fingerprints(
    nonce: &str,
    config: &Value,
    mcp: &[(String, Value)],
) -> Option<Map<String, Value>> {
    let settings = config.as_object()?;
    let mut out = Map::new();
    for (name, secret) in mcp {
        out.insert(
            format!("mcp:{name}"),
            fingerprint(nonce, &canonical_json(secret))?,
        );
    }
    for name in KEYED.iter().chain(&KEYED_URL).chain(&["anthropic"]) {
        let Some(entry) = settings.get(*name).filter(|entry| !entry.is_null()) else {
            continue;
        };
        if !entry.is_object() {
            return None;
        }
        let key = text(entry, "key").ok()?.map(js_trim).unwrap_or_default();
        if key.is_empty() {
            continue;
        }
        let mut fields = vec![("key", quoted(key))];
        if *name == "anthropic" {
            fields.push(("everyClaudeBot", "false".to_owned()));
        }
        let url = if *name == "anthropic" || KEYED_URL.contains(name) {
            text(entry, "url").ok()?.filter(|url| !url.is_empty())
        } else {
            None
        };
        if let Some(url) = url {
            if !js_trim(url).is_empty() && address_here(url) {
                continue;
            }
            fields.push(("url", quoted(url)));
        }
        fields.sort_by_key(|(field, _)| *field);
        let body: Vec<String> = fields
            .iter()
            .map(|(field, value)| format!("\"{field}\":{value}"))
            .collect();
        let canonical = format!("{{\"{name}\":{{{}}}}}", body.join(","));
        out.insert(format!("key:{name}"), fingerprint(nonce, &canonical)?);
    }
    if let Some((canonical, url)) = compat(settings)?
        && !url.is_some_and(|url| !js_trim(&url).is_empty() && address_here(&url))
    {
        out.insert(
            "key:openaiCompat".to_owned(),
            fingerprint(nonce, &canonical)?,
        );
    }
    if let Some(canonical) = open_code(settings)? {
        out.insert("key:opencodeGo".to_owned(), fingerprint(nonce, &canonical)?);
    }
    if let Some(composio) = settings.get("composio").filter(|entry| !entry.is_null()) {
        if !composio.is_object() {
            return None;
        }
        let key = text(composio, "apiKey")
            .ok()?
            .map(js_trim)
            .unwrap_or_default();
        let user = text(composio, "userId").ok()?.unwrap_or_default();
        if !key.is_empty() && !user.is_empty() && !key.starts_with("uak_") {
            let canonical = format!("{{\"apiKey\":{},\"userId\":{}}}", quoted(key), quoted(user));
            out.insert("composio".to_owned(), fingerprint(nonce, &canonical)?);
        }
    }
    Some(out)
}

/// The OpenAI-compatible fragment (every text of it that is not empty) and its address, `Some(None)` without a key.
fn compat(settings: &Map<String, Value>) -> Option<Option<(String, Option<String>)>> {
    let Some(entry) = settings
        .get("openaiCompat")
        .filter(|entry| !entry.is_null())
    else {
        return Some(None);
    };
    // Headers of its own are checked by Node's own schema, which this server does not read.
    if !entry.is_object() || entry.get("customHeaders").is_some() {
        return None;
    }
    let mut fields = Map::new();
    for name in ["key", "url", "model", "provider"] {
        let value = text(entry, name).ok()?.unwrap_or_default();
        let value = if name == "key" { js_trim(value) } else { value };
        if !value.is_empty() {
            fields.insert(name.to_owned(), value.into());
        }
    }
    if !fields.contains_key("key") {
        return Some(None);
    }
    let url = fields.get("url").and_then(Value::as_str).map(str::to_owned);
    Some(Some((
        canonical_json(&serde_json::json!({"openaiCompat": fields})),
        url,
    )))
}

fn open_code(settings: &Map<String, Value>) -> Option<Option<String>> {
    let Some(entry) = settings.get("opencodeGo").filter(|entry| !entry.is_null()) else {
        return Some(None);
    };
    if !entry.is_object() {
        return None;
    }
    let key = text(entry, "apiKey").ok()?.map(js_trim).unwrap_or_default();
    let providers = entry.get("providerKeys").map(|value| {
        let mut keys = value.as_object().cloned().unwrap_or_default();
        keys.retain(|_, value| value.is_string());
        keys
    });
    if key.is_empty() && providers.as_ref().is_none_or(Map::is_empty) {
        return Some(None);
    }
    let mut fields = Map::new();
    if !key.is_empty() {
        fields.insert("apiKey".to_owned(), key.into());
    }
    if let Some(providers) = providers {
        fields.insert("providerKeys".to_owned(), providers.into());
    }
    Some(Some(canonical_json(
        &serde_json::json!({"opencodeGo": fields}),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn open_code_keeps_text_provider_keys_in_utf16_order() {
        let settings =
            json!({"opencodeGo": {"providerKeys": {"\u{e000}": "a", "🚀": "b", "bad": 5}}});
        assert_eq!(
            open_code(settings.as_object().unwrap()).unwrap().unwrap(),
            "{\"opencodeGo\":{\"providerKeys\":{\"🚀\":\"b\",\"\u{e000}\":\"a\"}}}"
        );
        let settings = json!({"opencodeGo": {"providerKeys": {"bad": false}}});
        assert_eq!(open_code(settings.as_object().unwrap()), Some(None));
    }

    #[test]
    fn a_key_is_fingerprinted_under_the_nonce_and_a_local_address_stays() {
        let config = json!({"groq": {"key": " k "}, "xai": {"key": "k", "url": "http://localhost:1"}, "composio": {"apiKey": "uak_x", "userId": "u"}});
        let said = fingerprints("n", &config, &[]).unwrap();
        assert_eq!(said.keys().collect::<Vec<_>>(), ["key:groq"]);
        assert_eq!(said["key:groq"].as_str().unwrap().len(), 64);
        assert!(fingerprints("n", &json!({"groq": {"key": 5}}), &[]).is_none());
    }

    #[test]
    fn the_other_keys_move_unless_their_address_is_here() {
        let mcp = [("one".to_owned(), json!({"env": {}}))];
        let keys = |config: Value| {
            fingerprints("n", &config, &mcp).map(|said| said.keys().cloned().collect::<Vec<_>>())
        };
        assert_eq!(
            keys(json!({"openaiCompat": {"key": "k"}, "opencodeGo": {"providerKeys": {"a": "b"}}})),
            Some(vec![
                "mcp:one".into(),
                "key:openaiCompat".into(),
                "key:opencodeGo".into()
            ])
        );
        assert_eq!(
            keys(json!({"openaiCompat": {"key": "k", "url": "http://10.0.0.1"}, "opencodeGo": {}})),
            Some(vec!["mcp:one".into()])
        );
        assert_eq!(
            keys(json!({"openaiCompat": {"key": "k", "customHeaders": {}}})),
            None
        );
    }
}
