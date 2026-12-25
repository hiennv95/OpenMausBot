//! The fingerprints of the credentials in the settings that a move checks (`POST /api/cloud-send/verify-secrets`):
//! pinned Node's `connectionFingerprints` (server/cloud-connections.ts) for the key providers and the connected-apps key.

use super::audience::js_trim;
use super::changes::address_here;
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
pub fn fingerprints(nonce: &str, config: &Value) -> Option<Map<String, Value>> {
    let settings = config.as_object()?;
    if ["mcpServers", "openaiCompat", "opencodeGo"]
        .iter()
        .any(|name| settings.get(*name).is_some_and(|value| !value.is_null()))
    {
        return None;
    }
    let mut out = Map::new();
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_key_is_fingerprinted_under_the_nonce_and_a_local_address_stays() {
        let config = json!({"groq": {"key": " k "}, "xai": {"key": "k", "url": "http://localhost:1"}, "composio": {"apiKey": "uak_x", "userId": "u"}});
        let said = fingerprints("n", &config).unwrap();
        assert_eq!(said.keys().collect::<Vec<_>>(), ["key:groq"]);
        assert_eq!(said["key:groq"].as_str().unwrap().len(), 64);
        assert!(fingerprints("n", &json!({"mcpServers": {"a": {}}})).is_none());
        assert!(fingerprints("n", &json!({"groq": {"key": 5}})).is_none());
    }
}
