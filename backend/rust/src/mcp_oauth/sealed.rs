//! The sealed sign-in file (pinned Node server/mcp-oauth-sealed.ts): `{"v":1,"iv","tag","data"}`, AES-256-GCM under the
//! key the packaged desktop app hands over in `OMB_MCP_SIGN_IN_KEY`, bound to the file's own name.
//!
//! Security invariant: the backend binary takes the key out of its environment first in `main`, before any thread
//! exists, and hands it to `keep_at_start`; it is kept in memory only and never written anywhere.
use super::Document;
use crate::json_input;
use crate::workspace_backup::gcm::{Gcm, TAG_BYTES};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use serde_json::{Map, Value, json};
use std::sync::OnceLock;
use zeroize::Zeroizing;

pub const KEY_ENV: &str = "OMB_MCP_SIGN_IN_KEY";
pub const KEPT_ASIDE: usize = 3;
const IV_BYTES: usize = 12;

#[derive(Clone)]
pub enum Seal {
    Plain,
    Sealed(Zeroizing<[u8; 32]>),
    Locked,
}

/// `takeSignInSeal` over the value the environment held. Node's base64 reads either alphabet, with or without padding.
pub fn seal_from(value: Option<&str>) -> Seal {
    let Some(value) = value else {
        return Seal::Plain;
    };
    let decoded = [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD]
        .iter()
        .find_map(|engine| engine.decode(value.trim()).ok());
    match decoded.map(Zeroizing::new) {
        Some(bytes) if bytes.len() == 32 => {
            let mut key = Zeroizing::new([0u8; 32]);
            key.copy_from_slice(&bytes);
            Seal::Sealed(key)
        }
        _ => Seal::Locked,
    }
}

static AT_START: OnceLock<Seal> = OnceLock::new();

/// `takeSignInSeal`: the value `main` removed from the environment. Only the first call counts.
pub fn keep_at_start(value: Option<&std::ffi::OsStr>) {
    let value = value.map(|value| value.to_str().unwrap_or_default());
    let _ = AT_START.set(seal_from(value));
}

/// The seal `main` kept; a process that never called `keep_at_start` reads the environment without changing it.
pub fn at_start() -> Seal {
    AT_START
        .get_or_init(|| {
            let value = std::env::var_os(KEY_ENV)
                .map(|value| value.to_str().unwrap_or_default().to_owned());
            seal_from(value.as_deref())
        })
        .clone()
}

fn purpose(sealed_name: &str) -> Vec<u8> {
    format!("openmausbot mcp sign-ins v1 {sealed_name}").into_bytes()
}

/// What a sealed file carries: the document and, once a plain file was moved in, that file's SHA-256.
#[derive(Clone, Debug, PartialEq)]
pub struct Sealed {
    pub store: Value,
    pub migrated: Option<String>,
}

pub fn seal(key: &[u8; 32], sealed_name: &str, content: &Sealed, iv: [u8; IV_BYTES]) -> String {
    let mut inner = Map::new();
    inner.insert("store".into(), content.store.clone());
    if let Some(migrated) = &content.migrated {
        inner.insert("migrated".into(), Value::String(migrated.clone()));
    }
    let mut data = serde_json::to_vec(&Value::Object(inner)).expect("a document serializes");
    let mut gcm = Gcm::new(key, &iv, &purpose(sealed_name));
    gcm.encrypt(&mut data)
        .expect("a sign-in file is far below the GCM limit");
    let tag = gcm.seal();
    json!({ "v": 1, "iv": STANDARD.encode(iv), "tag": STANDARD.encode(tag), "data": STANDARD.encode(data) })
        .to_string()
}

/// None when the text is not a seal this key and file name wrote: another key, a changed or damaged file.
pub fn unseal(key: &[u8; 32], sealed_name: &str, text: &str) -> Option<Sealed> {
    let outer = json_input::from_str::<Value>(text).ok()?;
    if outer.get("v").and_then(Value::as_f64) != Some(1.0) {
        return None;
    }
    let field = |name: &str| {
        outer
            .get(name)?
            .as_str()
            .and_then(|value| STANDARD.decode(value).ok())
    };
    let iv: [u8; IV_BYTES] = field("iv")?.try_into().ok()?;
    let tag: [u8; TAG_BYTES] = field("tag")?.try_into().ok()?;
    let mut data = field("data")?;
    let mut gcm = Gcm::new(key, &iv, &purpose(sealed_name));
    gcm.decrypt(&mut data).ok()?;
    if !gcm.verify(&tag) {
        return None;
    }
    let opened = json_input::from_slice::<Value>(&data).ok()?;
    let object = opened.as_object()?;
    Some(Sealed {
        store: object.get("store")?.clone(),
        migrated: object
            .get("migrated")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

/// `mergeSignIns`: the sealed record stays unless the plain one is demonstrably newer: it holds tokens the sealed one
/// lacks, or tokens that expire later. The spent mark kept is the one that guards the refresh token kept.
pub fn merge(sealed: Option<&Document>, plain: &Document) -> Document {
    let mut out = Document::default();
    if let Some(sealed) = sealed {
        out.servers = sealed.servers.clone();
        out.spent_refresh = sealed.spent_refresh.clone();
    }
    for (name, record) in plain.servers.iter() {
        let newer = match out.servers.get(name) {
            None => true,
            Some(held) => match (&record.tokens, &held.tokens) {
                (None, _) => false,
                (Some(_), None) => true,
                (Some(mine), Some(theirs)) => {
                    mine.expires_at.unwrap_or(f64::NEG_INFINITY)
                        > theirs.expires_at.unwrap_or(f64::INFINITY)
                }
            },
        };
        if newer {
            out.servers.insert(name, record.clone());
        }
    }
    let mut names: Vec<String> = out
        .spent_refresh
        .iter()
        .map(|(name, _)| name.to_owned())
        .collect();
    for (name, _) in plain.spent_refresh.iter() {
        if !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
    }
    let mut spent_at = super::Ordered::default();
    for name in names {
        let sealed_mark = out.spent_refresh.get(&name).cloned();
        let plain_mark = plain.spent_refresh.get(&name).cloned();
        let refresh = out
            .servers
            .get(&name)
            .and_then(|record| record.tokens.as_ref())
            .and_then(|tokens| tokens.refresh.clone());
        let mark = [sealed_mark.clone(), plain_mark.clone()]
            .into_iter()
            .flatten()
            .find(|mark| Some(mark) == refresh.as_ref())
            .or(sealed_mark)
            .or(plain_mark);
        let Some(mark) = mark else { continue };
        out.spent_refresh.insert(&name, mark.clone());
        let times: Vec<f64> = [
            sealed
                .filter(|doc| doc.spent_refresh.get(&name) == Some(&mark))
                .and_then(|doc| doc.spent_at.get(&name).copied()),
            (plain.spent_refresh.get(&name) == Some(&mark))
                .then(|| plain.spent_at.get(&name).copied())
                .flatten(),
        ]
        .into_iter()
        .flatten()
        .collect();
        if let Some(at) = times.into_iter().reduce(f64::max) {
            spent_at.insert(&name, at);
        }
    }
    out.spent_at = spent_at;
    out
}

#[cfg(test)]
mod tests {
    use super::super::{Record, State, Tokens};
    use super::*;

    const NAME: &str = "mcp-oauth.sealed";

    #[test]
    fn a_seal_opens_with_its_key_and_name_only() {
        let key = [9u8; 32];
        let content = Sealed {
            store: json!({ "servers": {} }),
            migrated: Some("abc".into()),
        };
        let text = seal(&key, NAME, &content, [1; 12]);
        assert_eq!(unseal(&key, NAME, &text), Some(content));
        assert_eq!(unseal(&[8u8; 32], NAME, &text), None);
        assert_eq!(unseal(&key, "other.sealed", &text), None);
        assert_eq!(unseal(&key, NAME, "{}"), None);
    }

    #[test]
    fn the_key_is_32_bytes_of_base64() {
        assert!(matches!(seal_from(None), Seal::Plain));
        assert!(matches!(seal_from(Some("")), Seal::Locked));
        assert!(matches!(
            seal_from(Some(&STANDARD.encode([3u8; 32]))),
            Seal::Sealed(_)
        ));
        assert!(matches!(
            seal_from(Some(&STANDARD.encode([3u8; 16]))),
            Seal::Locked
        ));
    }

    fn with_tokens(expires_at: Option<f64>, refresh: &str) -> Record {
        Record {
            state: State::SignedIn,
            tokens: Some(Tokens {
                access: "a".into(),
                refresh: Some(refresh.into()),
                expires_at,
                scope: None,
            }),
            ..Record::needs_sign_in("u")
        }
    }

    #[test]
    fn the_plain_record_wins_only_when_newer() {
        let mut sealed = Document::default();
        sealed
            .servers
            .insert("a", with_tokens(Some(10.0), "sealed"));
        sealed.servers.insert("b", with_tokens(None, "sealed"));
        sealed.mark_spent("a", "plain", 3.0);
        let mut plain = Document::default();
        plain.servers.insert("a", with_tokens(Some(20.0), "plain"));
        plain.servers.insert("b", with_tokens(Some(20.0), "plain"));
        plain.servers.insert("c", Record::needs_sign_in("u"));
        plain.mark_spent("a", "plain", 5.0);
        let merged = merge(Some(&sealed), &plain);
        assert_eq!(
            merged
                .servers
                .get("a")
                .unwrap()
                .tokens
                .as_ref()
                .unwrap()
                .refresh
                .as_deref(),
            Some("plain")
        );
        assert_eq!(
            merged
                .servers
                .get("b")
                .unwrap()
                .tokens
                .as_ref()
                .unwrap()
                .refresh
                .as_deref(),
            Some("sealed")
        );
        assert!(merged.servers.contains("c"));
        assert_eq!(
            merged.spent_refresh.get("a").map(String::as_str),
            Some("plain")
        );
        assert_eq!(merged.spent_at.get("a"), Some(&5.0));
    }
}
