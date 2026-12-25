//! What only a move carries, each under its own id (`GET`, `PUT` and `DELETE /api/cloud-send/kind`), and the fingerprints of
//! saved credentials (`POST /api/cloud-send/verify-secrets`). Pinned Node: server/cloud-send-kinds.ts, cloud-send-verify.ts.
//!
//! This server runs no routines, calls, webhooks or app events and keeps no vault, so a request that would read or change one
//! of them is refused whole when a file of that store names what it is about. Nothing is read from a credential, and none is
//! ever computed with: where one may exist, the answer is a refusal.

use rustix::fs::{AtFlags, statat};
use serde_json::{Map, Value};
use std::fs::File;
use std::io;

pub const KIND_BODY_MAX: usize = 8 * 1024 * 1024;
pub const VERIFY_BODY_MAX: usize = 4096;
const SKILL_NAME_MAX: usize = 64;

/// The fields of a bot only a move carries, in the order Node lists them (`MOVE_BOT_PARTS`, flattened).
const MOVE_BOT_FIELDS: [&str; 12] = [
    "hidden",
    "pinned",
    "chiefOfStaff",
    "managedSections",
    "defaultBot",
    "sidebarHidden",
    "welcomed",
    "fallback",
    "projects",
    "playbooks",
    "installedPackage",
    "assignedSkills",
];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Bot,
    Routine,
    Call,
    Webhook,
    AppEvent,
    ImportedSkill,
    LibrarySkill,
}

pub struct Key {
    pub kind: Kind,
    pub id: String,
}

fn id(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn skill_name(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= SKILL_NAME_MAX
        && text.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

/// `^(bot|routine|call|webhook|app-event|imported-skill|library-skill):([\w-]{1,128})$`; skills by their own naming rule.
pub fn parse_key(text: Option<&str>) -> Option<Key> {
    let (kind, rest) = text?.split_once(':')?;
    let kind = match kind {
        "bot" => Kind::Bot,
        "routine" => Kind::Routine,
        "call" => Kind::Call,
        "webhook" => Kind::Webhook,
        "app-event" => Kind::AppEvent,
        "imported-skill" => Kind::ImportedSkill,
        "library-skill" => Kind::LibrarySkill,
        _ => return None,
    };
    if !id(rest) || (matches!(kind, Kind::ImportedSkill | Kind::LibrarySkill) && !skill_name(rest))
    {
        return None;
    }
    Some(Key {
        kind,
        id: rest.to_owned(),
    })
}

/// The files each automation store keeps its records in.
pub fn store_files(kind: Kind) -> &'static [&'static str] {
    match kind {
        Kind::Routine => &["routines.json", "routines-events.json"],
        Kind::Call => &["calendar-calls.json"],
        Kind::Webhook => &["webhooks.json", "webhooks-events.json"],
        Kind::AppEvent => &["app-triggers.json", "app-triggers-events.json"],
        _ => &[],
    }
}

/// The bot's own fields of a move: those that are set, as stored.
pub fn bot_record(bot: &Value) -> Value {
    let mut record = Map::new();
    for name in MOVE_BOT_FIELDS {
        if let Some(value) = bot.get(name) {
            record.insert(name.to_owned(), value.clone());
        }
    }
    Value::Object(record)
}

/// This computer's name as a person knows it (`thisComputerName`).
pub fn computer_name() -> String {
    let named = std::env::var("OMB_ENVIRONMENT_LABEL").ok();
    let host = || {
        rustix::system::uname()
            .nodename()
            .to_string_lossy()
            .into_owned()
    };
    let name = named
        .as_deref()
        .map(super::audience::js_trim)
        .filter(|name| !name.is_empty())
        .map_or_else(host, str::to_owned);
    let name = match name.len().checked_sub(6) {
        Some(at) if name.is_char_boundary(at) && name[at..].eq_ignore_ascii_case(".local") => {
            name[..at].to_owned()
        }
        _ => name,
    };
    name.chars().take(120).collect()
}

/// `{ v: 1, key, dataDir, record, ... }`: the key it names, or None where Node's schema, or its key, refuses the body.
pub fn put_asked(body: &Value) -> Option<Key> {
    let object = body.as_object()?;
    (object.get("v").and_then(Value::as_f64) == Some(1.0)).then_some(())?;
    let key = object.get("key")?.as_str()?;
    (key.chars().count() <= 200).then_some(())?;
    let data_dir = object.get("dataDir")?.as_str()?;
    (!data_dir.is_empty() && data_dir.chars().count() <= 4096).then_some(())?;
    object.contains_key("record").then_some(())?;
    let flags = ["absent", "sourceDefault", "copy", "first", "owned"]
        .iter()
        .all(|name| object.get(*name).is_none_or(Value::is_boolean));
    let ids = object.get("bringing").is_none_or(|list| {
        list.as_array().is_some_and(|list| {
            list.len() <= 10_000 && list.iter().all(|one| one.as_str().is_some_and(id))
        })
    });
    let runs = object
        .get("runs")
        .is_none_or(|runs| runs.as_array().is_some_and(|runs| runs.len() <= 2_000));
    let computer = object.get("computer").is_none_or(|name| {
        name.as_str()
            .is_some_and(|name| name.chars().count() <= 120)
    });
    (flags && ids && runs && computer).then_some(())?;
    parse_key(Some(key))
}

/// A nonce of at least 32 random bytes, base64url: `^[A-Za-z0-9_-]{43,128}$`.
pub fn verify_asked(body: &Value) -> bool {
    body.as_object()
        .and_then(|object| object.get("nonce"))
        .and_then(Value::as_str)
        .is_some_and(|nonce| {
            (43..=128).contains(&nonce.len())
                && nonce
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
}

/// The settings that hold a saved credential: a key for a model provider, a connector with its own headers or keys, Composio.
/// Where Node's `loadConfig` takes the same credentials from its environment.
/// What Node reads over a setting even when it is empty.
const OVERRIDE_VARIABLES: [&str; 5] = [
    "OPENAI_COMPAT_API_KEY",
    "OPENCODE_API_KEY",
    "OPENAI_COMPAT_URL",
    "OPENAI_COMPAT_MODEL",
    "OPENAI_COMPAT_PROVIDER",
];
const CREDENTIAL_VARIABLES: [&str; 13] = [
    "COMPOSIO_API_KEY",
    "OMB_OPENAI_API_KEY",
    "OMB_OPENROUTER_API_KEY",
    "OMB_ANTHROPIC_API_KEY",
    "XAI_API_KEY",
    "MISTRAL_API_KEY",
    "CEREBRAS_API_KEY",
    "OMB_GROQ_API_KEY",
    "OMB_GREENFERENCE_API_KEY",
    "OMB_MODELGO_API_KEY",
    "OMB_META_API_KEY",
    "OPENAI_COMPAT_API_KEY",
    "OPENCODE_API_KEY",
];
const VAULT_FILES: [&str; 2] = ["logins.json.enc", "member-secrets.json.enc"];

/// What `mcpServers` of a config keeps secret, or `None` where it cannot be said.
pub type McpSecrets = fn(&Value) -> Option<Vec<(String, Value)>>;

/// The fingerprints Node answers for the credentials of the settings, `None` where a variable or a setting this server does not
/// read as Node does may hold one.
fn settings_fingerprints(
    root: &File,
    nonce: &str,
    mcp: McpSecrets,
) -> io::Result<Option<serde_json::Map<String, Value>>> {
    if CREDENTIAL_VARIABLES
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
        || OVERRIDE_VARIABLES
            .iter()
            .any(|name| std::env::var_os(name).is_some())
    {
        return Ok(None);
    }
    let Some(read) = super::moves::read_file(root, "config.json")? else {
        return Ok(Some(serde_json::Map::new()));
    };
    let Some(config) = read.and_then(|bytes| crate::json_input::from_slice::<Value>(&bytes).ok())
    else {
        return Ok(None);
    };
    Ok(mcp(&config).and_then(|mcp| super::connections::fingerprints(nonce, &config, &mcp)))
}

/// The same, where no vault keeps a credential beside the settings.
pub fn credential_fingerprints(
    root: &File,
    nonce: &str,
    mcp: McpSecrets,
) -> io::Result<Option<serde_json::Map<String, Value>>> {
    if VAULT_FILES
        .iter()
        .any(|name| statat(root, *name, AtFlags::SYMLINK_NOFOLLOW).is_ok())
    {
        return Ok(None);
    }
    settings_fingerprints(root, nonce, mcp)
}

/// The ids of the connections this server has, as Node's `listConnections` names them, or `None` where it cannot say.
pub fn connection_ids(root: &File, mcp: McpSecrets) -> io::Result<Option<Vec<String>>> {
    let personal = super::moves::read_file(root, "config.json")?
        .flatten()
        .and_then(|bytes| crate::json_input::from_slice::<Value>(&bytes).ok())
        .and_then(|config| {
            let key = config["composio"]["apiKey"].as_str()?;
            Some(super::audience::js_trim(key).starts_with("uak_"))
        })
        .unwrap_or(false);
    if personal {
        return Ok(None);
    }
    Ok(credential_fingerprints(root, "ids", mcp)?.map(|said| {
        let mut ids: Vec<String> = said.keys().cloned().collect();
        ids.sort();
        ids
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_key_names_a_kind_and_an_id() {
        assert!(matches!(
            parse_key(Some("bot:abc-1")),
            Some(Key {
                kind: Kind::Bot,
                ..
            })
        ));
        assert!(matches!(
            parse_key(Some("app-event:x_y")),
            Some(Key {
                kind: Kind::AppEvent,
                ..
            })
        ));
        for refused in [
            None,
            Some(""),
            Some("bot"),
            Some("bot:"),
            Some("bots:a"),
            Some("bot:a b"),
            Some("imported-skill:Upper"),
            Some("library-skill:-a"),
            Some("library-skill:a--b"),
        ] {
            assert!(parse_key(refused).is_none(), "{refused:?}");
        }
        assert!(parse_key(Some("library-skill:a-b-1")).is_some());
    }

    #[test]
    fn a_bot_record_is_the_fields_a_move_carries_that_are_set() {
        let bot = json!({"id": "a", "name": "x", "hidden": null, "pinned": true, "assignedSkills": ["s"]});
        assert_eq!(
            bot_record(&bot),
            json!({"hidden": null, "pinned": true, "assignedSkills": ["s"]})
        );
        assert_eq!(bot_record(&json!({"id": "a"})), json!({}));
    }

    #[test]
    fn a_nonce_is_long_enough_and_plain() {
        assert!(verify_asked(&json!({"nonce": "a".repeat(43)})));
        assert!(!verify_asked(&json!({"nonce": "a".repeat(42)})));
        assert!(!verify_asked(&json!({"nonce": "a".repeat(129)})));
        assert!(!verify_asked(
            &json!({"nonce": format!("{}+", "a".repeat(43))})
        ));
        assert!(!verify_asked(&json!({})));
    }
}
