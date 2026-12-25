//! The saved Netlify token a person's Delete may use for a bot (pinned Node `savedNetlifyToken` in
//! server/host/netlify-sites.ts and `VaultStore.usableSecret` in server/vault-store.ts), off a Team Cloud: the team's
//! secret named "Netlify personal access token" that the bot may use as a file.
//!
//! Security invariant: the token is read only to go in the one Delete request; it is never written, logged or answered.
//! The Vault is sealed under `logins-key` (AES-256-GCM, key = SHA-256 of the key file's hex text), as
//! server/browser-sites.ts `encryptBrowserState` seals it.
use super::js_length;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::Path;
use unicode_normalization::UnicodeNormalization;

pub const LOGINS_FILE: &str = "logins.json.enc";
pub const KEY_FILE: &str = "logins-key";
const NAME_MAX: usize = 80;
const VALUE_MAX_BYTES: usize = 65_536;
const FILE_MAX: u64 = 64 * 1024 * 1024;

/// `vaultNameKey`.
pub fn name_key(name: &str) -> String {
    let lowered: String = name.nfkc().collect::<String>().to_lowercase();
    let mut out = String::new();
    let mut gap = false;
    for c in lowered.chars() {
        if c.is_alphanumeric() {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.push(c);
        } else {
            gap = true;
        }
    }
    out
}

fn number(value: &Value) -> bool {
    value.is_number()
}

/// `diskSecretSchema`, all of it: one secret the schema refuses makes Node read the whole Vault as empty.
fn secret_ok(secret: &Value) -> bool {
    let text = |key: &str| secret[key].as_str().filter(|value| !value.is_empty());
    let bots_ok = secret["bots"] == "all"
        || secret["bots"]
            .as_array()
            .is_some_and(|bots| bots.iter().all(Value::is_string));
    text("id").is_some()
        && text("name").is_some_and(|name| js_length(name) <= NAME_MAX)
        && text("value").is_some_and(|value| value.len() <= VALUE_MAX_BYTES)
        && matches!(secret["source"].as_str(), Some("card" | "settings"))
        && bots_ok
        && secret.get("refOnly").is_none_or(|flag| flag == true)
        && number(&secret["createdAt"])
        && number(&secret["updatedAt"])
        && secret.get("lastUsedAt").is_none_or(number)
}

/// The Vault's secrets, or none when it is missing or cannot be opened (Node then reads it as empty).
pub fn secrets(plain: &[u8]) -> Vec<Value> {
    let Ok(file) = crate::json_input::from_slice::<Value>(plain) else {
        return Vec::new();
    };
    if file["version"] != 1 || !file["logins"].is_array() {
        return Vec::new();
    }
    let secrets = match file.get("secrets") {
        None => return Vec::new(),
        Some(Value::Array(secrets)) => secrets,
        Some(_) => return Vec::new(),
    };
    if !secrets.iter().all(secret_ok) {
        return Vec::new();
    }
    secrets.clone()
}

/// `usableSecret(TOKEN_LABEL, botId, "file", TEAM_READER)`: a team secret (no `person`) by this name that the bot may use
/// as a file; one kept to some bots before one for every bot, then the newest.
pub fn usable<'a>(secrets: &'a [Value], name: &str, bot: &str) -> Option<&'a str> {
    let key = name_key(name);
    let mut matches: Vec<&Value> = secrets
        .iter()
        .filter(|secret| {
            secret["name"]
                .as_str()
                .is_some_and(|name| name_key(name) == key)
                && (secret["bots"] == "all"
                    || secret["bots"]
                        .as_array()
                        .is_some_and(|bots| bots.iter().any(|one| one == bot)))
                && secret.get("person").is_none_or(Value::is_null)
                && secret["refOnly"] != true
        })
        .collect();
    let updated = |secret: &Value| secret["updatedAt"].as_f64().unwrap_or(0.0);
    matches.sort_by(|a, b| {
        (b["bots"] != "all")
            .cmp(&(a["bots"] != "all"))
            .then(updated(b).total_cmp(&updated(a)))
    });
    matches.first().and_then(|secret| secret["value"].as_str())
}

fn read_small(path: &Path) -> Option<Vec<u8>> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > FILE_MAX {
        return None;
    }
    std::fs::read(path).ok()
}

/// The token a Delete of this bot's site may use, read fresh from the data folder.
pub fn netlify_token(data: &Path, bot: &str) -> Option<String> {
    let key = String::from_utf8(read_small(&data.join(KEY_FILE))?).ok()?;
    let key = key.trim();
    if key.len() != 64
        || !key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return None;
    }
    let sealed = read_small(&data.join(LOGINS_FILE))?;
    if sealed.len() < 29 {
        return None;
    }
    let key: [u8; 32] = Sha256::digest(key.as_bytes()).into();
    let plain = crate::webhooks::seal::open(&key, &sealed)?;
    usable(&secrets(&plain), super::netlify::TOKEN_LABEL, bot).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn secret(name: &str, value: &str, bots: Value, updated: u64) -> Value {
        json!({"id": value, "name": name, "value": value, "source": "card", "bots": bots, "createdAt": 1, "updatedAt": updated})
    }

    #[test]
    fn the_name_key_folds_case_width_and_punctuation() {
        assert_eq!(
            name_key("  Netlify personal-access TOKEN! "),
            "netlify personal access token"
        );
        assert_eq!(
            name_key("ＮＥＴＬＩＦＹ personal access token"),
            "netlify personal access token"
        );
    }

    #[test]
    fn a_secret_kept_to_the_bot_comes_before_one_for_every_bot_then_the_newest() {
        let label = super::super::netlify::TOKEN_LABEL;
        let secrets = vec![
            secret(label, "all-new", json!("all"), 9),
            secret(label, "kept-old", json!(["b"]), 1),
            secret(label, "kept-new", json!(["b"]), 5),
            secret(label, "other-bot", json!(["c"]), 99),
        ];
        assert_eq!(usable(&secrets, label, "b"), Some("kept-new"));
        assert_eq!(usable(&secrets, label, "z"), Some("all-new"));
    }

    #[test]
    fn a_members_own_secret_and_a_reference_only_secret_are_never_used() {
        let label = super::super::netlify::TOKEN_LABEL;
        let mut own = secret(label, "own", json!("all"), 1);
        own["person"] = json!("p");
        let mut reference = secret(label, "ref", json!("all"), 2);
        reference["refOnly"] = json!(true);
        assert_eq!(usable(&[own, reference], label, "b"), None);
    }

    #[test]
    fn one_secret_the_schema_refuses_empties_the_vault() {
        let good = secret("n", "v", json!("all"), 1);
        let plain = |secrets: Vec<Value>| {
            serde_json::to_vec(&json!({"version": 1, "logins": [], "secrets": secrets})).unwrap()
        };
        assert_eq!(secrets(&plain(vec![good.clone()])).len(), 1);
        let mut bad = good.clone();
        bad["source"] = json!("phone");
        assert!(secrets(&plain(vec![good, bad])).is_empty());
        assert!(secrets(b"{}").is_empty());
    }
}
