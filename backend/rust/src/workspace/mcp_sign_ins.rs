//! The MCP sign-ins kept in plain `mcp-oauth.json`, as pinned Node's McpOAuthStore keeps them off a sealing desktop
//! (server/mcp-oauth-store.ts, server/mcp-oauth-sealed.ts): read through on every call, and a file that is not one reads
//! as none.
use omb_backend::memory::store::write_atomic;
use serde_json::{Map, Value};
use std::io;
use std::path::{Path, PathBuf};

pub(super) const FILE: &str = "mcp-oauth.json";
/// Set by the packaged desktop app to seal sign-ins (server/mcp-oauth-sealed.ts `MCP_SIGN_IN_KEY_ENV`).
const SEAL_KEY: &str = "OMB_MCP_SIGN_IN_KEY";
const RECORD_KEYS: [&str; 12] = [
    "url",
    "state",
    "issuer",
    "clientId",
    "clientSecret",
    "tokenAuth",
    "redirectUri",
    "tokenEndpoint",
    "revocationEndpoint",
    "tokens",
    "account",
    "refused",
];
const TEXT_KEYS: [&str; 7] = [
    "issuer",
    "clientId",
    "clientSecret",
    "redirectUri",
    "tokenEndpoint",
    "revocationEndpoint",
    "account",
];

pub(super) struct SignIns {
    file: PathBuf,
}

#[derive(Default)]
struct Document {
    servers: Map<String, Value>,
    spent_refresh: Map<String, Value>,
    spent_at: Map<String, Value>,
}

/// None where the desktop app hands over a sealing key, whose sealed or locked sign-ins this backend does not read yet.
pub(super) fn open(directory: &Path) -> Option<SignIns> {
    std::env::var_os(SEAL_KEY).is_none().then(|| SignIns {
        file: directory.join(FILE),
    })
}

fn text(value: &Value) -> bool {
    value.is_string()
}

fn tokens(value: &Value) -> Option<Value> {
    let fields = value.as_object()?;
    let access = fields
        .get("access")?
        .as_str()
        .filter(|access| !access.is_empty())?;
    let mut out = Map::new();
    out.insert("access".into(), access.into());
    if let Some(refresh) = fields.get("refresh") {
        out.insert(
            "refresh".into(),
            refresh
                .as_str()
                .filter(|refresh| !refresh.is_empty())?
                .into(),
        );
    }
    if let Some(at) = fields.get("expiresAt") {
        out.insert("expiresAt".into(), at.as_number()?.clone().into());
    }
    if let Some(scope) = fields.get("scope") {
        out.insert("scope".into(), scope.as_str()?.into());
    }
    Some(Value::Object(out))
}

/// zod's `recordSchema.parse`: the fields in its order, unknown ones left out; None when one has the wrong shape.
fn record(value: &Value) -> Option<Value> {
    let fields = value.as_object()?;
    let mut out = Map::new();
    for key in &RECORD_KEYS {
        let Some(field) = fields.get(*key) else {
            if matches!(*key, "url" | "state") {
                return None;
            }
            continue;
        };
        let kept = match *key {
            "url" if text(field) => field.clone(),
            "state" if matches!(field.as_str(), Some("needs-sign-in" | "signed-in")) => {
                field.clone()
            }
            "tokenAuth"
                if matches!(
                    field.as_str(),
                    Some("client_secret_post" | "client_secret_basic")
                ) =>
            {
                field.clone()
            }
            "tokens" => tokens(field)?,
            "refused" if field.as_str() == Some("agent-app") => field.clone(),
            key if TEXT_KEYS.contains(&key) && text(field) => field.clone(),
            _ => return None,
        };
        out.insert((*key).into(), kept);
    }
    Some(Value::Object(out))
}

fn document(raw: &Value) -> Option<Document> {
    let fields = raw.as_object()?;
    let map = |key: &str| -> Option<Map<String, Value>> {
        match fields.get(key) {
            None => Some(Map::new()),
            Some(Value::Object(entries)) => Some(entries.clone()),
            Some(_) => None,
        }
    };
    let mut servers = Map::new();
    for (name, value) in map("servers")? {
        servers.insert(name, record(&value)?);
    }
    let spent_refresh = map("spentRefresh")?;
    if !spent_refresh
        .values()
        .all(|token| token.as_str().is_some_and(|token| !token.is_empty()))
    {
        return None;
    }
    let spent_at = map("spentAt")?;
    if !spent_at.values().all(Value::is_number) {
        return None;
    }
    Some(Document {
        servers,
        spent_refresh,
        spent_at,
    })
}

impl SignIns {
    fn read(&self) -> Document {
        std::fs::read(&self.file)
            .ok()
            .and_then(|bytes| omb_backend::json_input::from_slice::<Value>(&bytes).ok())
            .and_then(|raw| document(&raw))
            .unwrap_or_default()
    }

    fn write(&self, document: Document) -> io::Result<()> {
        let mut whole = serde_json::json!({
            "servers": document.servers,
            "spentRefresh": document.spent_refresh,
            "spentAt": document.spent_at,
        });
        omb_backend::memory::adopt::as_js_numbers(&mut whole);
        if let Some(parent) = self.file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        write_atomic(
            &self.file,
            &serde_json::to_string_pretty(&whole).map_err(io::Error::other)?,
        )
    }

    /// The record kept under `name` for exactly this address.
    pub(super) fn get(&self, name: &str, url: &str) -> Option<Map<String, Value>> {
        let found = self.read().servers.remove(name)?;
        let found = match found {
            Value::Object(found) => found,
            _ => return None,
        };
        (found.get("url").and_then(Value::as_str) == Some(url)).then_some(found)
    }

    /// No write when nothing is kept under `name`, as Node's `delete`.
    pub(super) fn delete(&self, name: &str) -> io::Result<()> {
        let mut document = self.read();
        if !document.servers.contains_key(name) && !document.spent_refresh.contains_key(name) {
            return Ok(());
        }
        document.servers.shift_remove(name);
        document.spent_refresh.shift_remove(name);
        document.spent_at.shift_remove(name);
        self.write(document)
    }
}
