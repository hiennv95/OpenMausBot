//! MCP sign-ins as pinned Node keeps them (server/mcp-oauth-store.ts, mcp-oauth-sealed.ts, mcp-oauth-refresh.ts,
//! mcp-oauth-form.ts): one record per server in `mcp-oauth.json`, or sealed in `mcp-oauth.sealed`, never in config.json.
//!
//! Security invariant: an access token, a refresh token or an issued client secret never goes into a log, an error or an
//! answer. A record's endpoints are https, or http on this computer only.
pub mod disk;
pub mod form;
mod gcm;
pub mod refresh;
pub mod sealed;

use crate::json_input;
use serde_json::{Map, Value};

pub const FILE: &str = "mcp-oauth.json";
pub const SEALED_FILE: &str = "mcp-oauth.sealed";
pub const CALLBACK_PATH: &str = "/mcp-oauth/callback";
pub const GOOGLE_ACCOUNT_KEY: &str = "google:account";
pub const REFRESH_MARGIN_MS: f64 = 120_000.0;
pub const REFUSED_RENEW_MS: f64 = 60_000.0;

const GOOGLE_SERVICES: [(&str, &str); 9] = [
    ("google-gmail", "https://gmailmcp.googleapis.com/mcp/v1"),
    (
        "google-calendar",
        "https://calendarmcp.googleapis.com/mcp/v1",
    ),
    ("google-drive", "https://drivemcp.googleapis.com/mcp/v1"),
    ("google-docs", "https://docsmcp.googleapis.com/mcp/v1"),
    ("google-sheets", "https://sheetsmcp.googleapis.com/mcp/v1"),
    ("google-slides", "https://slidesmcp.googleapis.com/mcp/v1"),
    ("google-tasks", "https://tasksmcp.googleapis.com/mcp/v1"),
    ("google-chat", "https://chatmcp.googleapis.com/mcp/v1"),
    ("google-contacts", "https://people.googleapis.com/mcp/v1"),
];

/// A Google service entry shares the one Google sign-in (`google:account`), which this backend does not keep yet.
pub fn google_service(name: &str, url: &str) -> bool {
    GOOGLE_SERVICES
        .iter()
        .any(|(service, at)| *service == name && *at == url)
}

pub fn google_name(name: &str) -> bool {
    GOOGLE_SERVICES.iter().any(|(service, _)| *service == name)
}

pub fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

/// `mcpOAuthRedirectUri`: FNV-1a over the address's code points, each read as its first UTF-16 unit.
pub fn redirect_uri(url: &str) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for c in url.chars() {
        let code = c as u32;
        let unit = if code > 0xFFFF {
            0xD800 + ((code - 0x1_0000) >> 10)
        } else {
            code
        };
        hash ^= unit;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("http://127.0.0.1:{}{CALLBACK_PATH}", 20_000 + hash % 20_000)
}

/// `isAllowedAuthUrl`: https anywhere, http only to this computer.
pub fn allowed_endpoint(value: &str) -> bool {
    let Ok(url) = url::Url::parse(value) else {
        return false;
    };
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    match url.scheme() {
        "https" => url.host_str().is_some(),
        "http" => matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")),
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    NeedsSignIn,
    SignedIn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenAuth {
    Post,
    Basic,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tokens {
    pub access: String,
    pub refresh: Option<String>,
    pub expires_at: Option<f64>,
    pub scope: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub url: String,
    pub state: State,
    pub issuer: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub token_auth: Option<TokenAuth>,
    pub redirect_uri: Option<String>,
    pub token_endpoint: Option<String>,
    pub revocation_endpoint: Option<String>,
    pub tokens: Option<Tokens>,
    pub account: Option<String>,
    pub refused: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthState {
    SignedIn,
    NeedsSignIn,
    None,
}

impl AuthState {
    pub fn word(self) -> Option<&'static str> {
        match self {
            AuthState::SignedIn => Some("signed-in"),
            AuthState::NeedsSignIn => Some("needs-sign-in"),
            AuthState::None => None,
        }
    }
}

/// `authState` for an entry that is not a Google service.
pub fn auth_state(record: Option<&Record>) -> AuthState {
    match record {
        None => AuthState::None,
        Some(record) if record.state == State::SignedIn && record.tokens.is_some() => {
            AuthState::SignedIn
        }
        Some(_) => AuthState::NeedsSignIn,
    }
}

impl Record {
    pub fn needs_sign_in(url: &str) -> Self {
        Record {
            url: url.to_owned(),
            state: State::NeedsSignIn,
            issuer: None,
            client_id: None,
            client_secret: None,
            token_auth: None,
            redirect_uri: None,
            token_endpoint: None,
            revocation_endpoint: None,
            tokens: None,
            account: None,
            refused: false,
        }
    }

    /// `markNeedsSignIn`: the record without its tokens, at this address.
    pub fn signed_out(&self, url: &str) -> Self {
        Record {
            url: url.to_owned(),
            state: State::NeedsSignIn,
            tokens: None,
            ..self.clone()
        }
    }

    pub fn same_sign_in(&self, other: &Record) -> bool {
        Record {
            refused: false,
            ..self.clone()
        } == Record {
            refused: false,
            ..other.clone()
        }
    }

    /// The record as zod's `recordSchema` reads it: a plain object, unknown keys left out, every known one of its type.
    pub fn parse(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let text = |key: &str| -> Result<Option<String>, ()> {
            match object.get(key) {
                None => Ok(None),
                Some(Value::String(text)) => Ok(Some(text.clone())),
                Some(_) => Err(()),
            }
        };
        let url = match object.get("url") {
            Some(Value::String(url)) => url.clone(),
            _ => return None,
        };
        let state = match object.get("state").and_then(Value::as_str) {
            Some("needs-sign-in") => State::NeedsSignIn,
            Some("signed-in") => State::SignedIn,
            _ => return None,
        };
        let token_auth = match object.get("tokenAuth") {
            None => None,
            Some(Value::String(word)) if word == "client_secret_post" => Some(TokenAuth::Post),
            Some(Value::String(word)) if word == "client_secret_basic" => Some(TokenAuth::Basic),
            Some(_) => return None,
        };
        let tokens = match object.get("tokens") {
            None => None,
            Some(value) => Some(Tokens::parse(value)?),
        };
        let refused = match object.get("refused") {
            None => false,
            Some(Value::String(word)) if word == "agent-app" => true,
            Some(_) => return None,
        };
        Some(Record {
            url,
            state,
            issuer: text("issuer").ok()?,
            client_id: text("clientId").ok()?,
            client_secret: text("clientSecret").ok()?,
            token_auth,
            redirect_uri: text("redirectUri").ok()?,
            token_endpoint: text("tokenEndpoint").ok()?,
            revocation_endpoint: text("revocationEndpoint").ok()?,
            tokens,
            account: text("account").ok()?,
            refused,
        })
    }

    pub fn to_value(&self) -> Value {
        let mut out = Map::new();
        out.insert("url".into(), Value::String(self.url.clone()));
        out.insert(
            "state".into(),
            Value::String(
                match self.state {
                    State::NeedsSignIn => "needs-sign-in",
                    State::SignedIn => "signed-in",
                }
                .into(),
            ),
        );
        let mut text = |key: &str, value: &Option<String>| {
            if let Some(value) = value {
                out.insert(key.into(), Value::String(value.clone()));
            }
        };
        text("issuer", &self.issuer);
        text("clientId", &self.client_id);
        text("clientSecret", &self.client_secret);
        if let Some(auth) = self.token_auth {
            out.insert(
                "tokenAuth".into(),
                Value::String(
                    match auth {
                        TokenAuth::Post => "client_secret_post",
                        TokenAuth::Basic => "client_secret_basic",
                    }
                    .into(),
                ),
            );
        }
        let mut text = |key: &str, value: &Option<String>| {
            if let Some(value) = value {
                out.insert(key.into(), Value::String(value.clone()));
            }
        };
        text("redirectUri", &self.redirect_uri);
        text("tokenEndpoint", &self.token_endpoint);
        text("revocationEndpoint", &self.revocation_endpoint);
        if let Some(tokens) = &self.tokens {
            out.insert("tokens".into(), tokens.to_value());
        }
        if let Some(account) = &self.account {
            out.insert("account".into(), Value::String(account.clone()));
        }
        if self.refused {
            out.insert("refused".into(), Value::String("agent-app".into()));
        }
        Value::Object(out)
    }
}

impl Tokens {
    fn parse(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let access = match object.get("access") {
            Some(Value::String(access)) if !access.is_empty() => access.clone(),
            _ => return None,
        };
        let refresh = match object.get("refresh") {
            None => None,
            Some(Value::String(refresh)) if !refresh.is_empty() => Some(refresh.clone()),
            Some(_) => return None,
        };
        let expires_at = match object.get("expiresAt") {
            None => None,
            Some(Value::Number(at)) => Some(at.as_f64()?),
            Some(_) => return None,
        };
        let scope = match object.get("scope") {
            None => None,
            Some(Value::String(scope)) => Some(scope.clone()),
            Some(_) => return None,
        };
        Some(Tokens {
            access,
            refresh,
            expires_at,
            scope,
        })
    }

    fn to_value(&self) -> Value {
        let mut out = Map::new();
        out.insert("access".into(), Value::String(self.access.clone()));
        if let Some(refresh) = &self.refresh {
            out.insert("refresh".into(), Value::String(refresh.clone()));
        }
        if let Some(at) = self.expires_at {
            out.insert("expiresAt".into(), crate::routines::js_json_number(at));
        }
        if let Some(scope) = &self.scope {
            out.insert("scope".into(), Value::String(scope.clone()));
        }
        Value::Object(out)
    }
}

/// A JSON object's keys in insertion order, kept apart from serde_json's map so a removal never reorders the rest.
#[derive(Clone, Debug, PartialEq)]
pub struct Ordered<T>(Vec<(String, T)>);

impl<T> Default for Ordered<T> {
    fn default() -> Self {
        Ordered(Vec::new())
    }
}

impl<T> Ordered<T> {
    pub fn get(&self, key: &str) -> Option<&T> {
        self.0
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    pub fn contains(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    pub fn insert(&mut self, key: &str, value: T) {
        match self.0.iter_mut().find(|(name, _)| name == key) {
            Some(slot) => slot.1 = value,
            None => self.0.push((key.to_owned(), value)),
        }
    }

    pub fn remove(&mut self, key: &str) -> bool {
        let before = self.0.len();
        self.0.retain(|(name, _)| name != key);
        self.0.len() != before
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &T)> {
        self.0.iter().map(|(name, value)| (name.as_str(), value))
    }

    /// The order `JSON.stringify` writes an object in: array-index keys first, ascending, then the rest as inserted.
    fn js_order(&self) -> Vec<(&str, &T)> {
        let index = |key: &str| -> Option<u32> {
            let parsed = key.parse::<u32>().ok()?;
            (parsed != u32::MAX && parsed.to_string() == key).then_some(parsed)
        };
        let mut indexed: Vec<(u32, &str, &T)> = self
            .0
            .iter()
            .filter_map(|(name, value)| index(name).map(|at| (at, name.as_str(), value)))
            .collect();
        indexed.sort_by_key(|(at, _, _)| *at);
        let mut out: Vec<(&str, &T)> = indexed
            .into_iter()
            .map(|(_, name, value)| (name, value))
            .collect();
        out.extend(
            self.0
                .iter()
                .filter(|(name, _)| index(name).is_none())
                .map(|(name, value)| (name.as_str(), value)),
        );
        out
    }
}

/// The whole store file: `{ servers, spentRefresh, spentAt }`, every map present.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Document {
    pub servers: Ordered<Record>,
    pub spent_refresh: Ordered<String>,
    pub spent_at: Ordered<f64>,
}

impl Document {
    /// zod's `fileSchema`: one record that does not parse makes the whole document unreadable, as in Node.
    pub fn parse(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let mut document = Document::default();
        if let Some(servers) = object.get("servers") {
            for (name, record) in servers.as_object()? {
                document.servers.insert(name, Record::parse(record)?);
            }
        }
        if let Some(spent) = object.get("spentRefresh") {
            for (name, token) in spent.as_object()? {
                match token {
                    Value::String(token) if !token.is_empty() => {
                        document.spent_refresh.insert(name, token.clone())
                    }
                    _ => return None,
                }
            }
        }
        if let Some(times) = object.get("spentAt") {
            for (name, at) in times.as_object()? {
                document.spent_at.insert(name, at.as_f64()?);
            }
        }
        Some(document)
    }

    /// The text of a file as Node reads it: UTF-8 with replacement characters, then JSON.
    pub fn parse_text(bytes: &[u8]) -> Option<Self> {
        let text = String::from_utf8_lossy(bytes);
        let value = json_input::from_str::<Value>(&text).ok()?;
        Document::parse(&value)
    }

    pub fn to_value(&self) -> Value {
        let mut servers = Map::new();
        for (name, record) in self.servers.js_order() {
            servers.insert(name.to_owned(), record.to_value());
        }
        let mut spent = Map::new();
        for (name, token) in self.spent_refresh.js_order() {
            spent.insert(name.to_owned(), Value::String(token.clone()));
        }
        let mut times = Map::new();
        for (name, at) in self.spent_at.js_order() {
            times.insert(name.to_owned(), crate::routines::js_json_number(*at));
        }
        let mut out = Map::new();
        out.insert("servers".into(), Value::Object(servers));
        out.insert("spentRefresh".into(), Value::Object(spent));
        out.insert("spentAt".into(), Value::Object(times));
        Value::Object(out)
    }

    /// `JSON.stringify(document, null, 2)`.
    pub fn text(&self) -> String {
        serde_json::to_string_pretty(&self.to_value()).expect("a document always serializes")
    }

    pub fn get(&self, name: &str, url: &str) -> Option<&Record> {
        self.servers.get(name).filter(|record| record.url == url)
    }

    /// `delete`: false when there was nothing to remove, so nothing is written.
    pub fn delete(&mut self, name: &str) -> bool {
        if !self.servers.contains(name) && !self.spent_refresh.contains(name) {
            return false;
        }
        self.servers.remove(name);
        self.spent_refresh.remove(name);
        self.spent_at.remove(name);
        true
    }

    pub fn forget_spent(&mut self, name: &str) -> bool {
        if !self.spent_refresh.contains(name) {
            return false;
        }
        self.spent_refresh.remove(name);
        self.spent_at.remove(name);
        true
    }

    pub fn mark_spent(&mut self, name: &str, token: &str, at: f64) {
        self.spent_refresh.insert(name, token.to_owned());
        self.spent_at.insert(name, at);
    }

    pub fn clear_spent(&mut self, name: &str, token: &str) -> bool {
        if self.spent_refresh.get(name).map(String::as_str) != Some(token) {
            return false;
        }
        self.spent_refresh.remove(name);
        self.spent_at.remove(name);
        true
    }

    /// Whether the document holds anything a locked store may not keep in memory.
    pub fn holds_secret(&self) -> bool {
        !self.spent_refresh.is_empty()
            || self
                .servers
                .iter()
                .any(|(_, record)| record.tokens.is_some() || record.client_secret.is_some())
    }
}

/// The app a configured entry names (`oauth.clientId`, `oauth.clientSecret` in config.json), read when needed.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfiguredClient {
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
}

/// A configured secret that names a Vault item is resolved by the Vault, which this backend does not read here.
pub fn vault_pointer(secret: &str) -> bool {
    secret.match_indices("vault:").any(|(at, _)| {
        secret[..at]
            .chars()
            .next_back()
            .is_none_or(|before| !(before.is_alphanumeric() || before == '_' || before == '-'))
    })
}

#[derive(Debug, PartialEq)]
pub enum Client {
    Auth(form::ClientAuth),
    Missing,
    Unsupported,
}

/// `recordClient`: the proof a token request carries for this record.
pub fn record_client(record: &Record, configured: Option<&ConfiguredClient>) -> Client {
    let Some(id) = record.client_id.clone() else {
        return Client::Missing;
    };
    let Some(auth) = record.token_auth else {
        return Client::Auth(form::ClientAuth {
            id,
            secret: None,
            method: form::Method::None,
        });
    };
    let method = match auth {
        TokenAuth::Post => form::Method::Post,
        TokenAuth::Basic => form::Method::Basic,
    };
    if let Some(secret) = &record.client_secret {
        return Client::Auth(form::ClientAuth {
            id,
            secret: Some(secret.clone()),
            method,
        });
    }
    match configured {
        Some(app) if app.client_id.as_deref() == Some(id.as_str()) => match &app.client_secret {
            Some(secret) if vault_pointer(secret) => Client::Unsupported,
            Some(secret) if !secret.is_empty() => Client::Auth(form::ClientAuth {
                id,
                secret: Some(secret.clone()),
                method,
            }),
            _ => Client::Missing,
        },
        _ => Client::Missing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_document_reads_and_writes_as_node_does() {
        let text = r#"{"servers":{"b":{"state":"signed-in","url":"https://b.example/mcp","extra":1,"tokens":{"access":"a","expiresAt":1.7e12}}},"spentRefresh":{},"spentAt":{"b":5}}"#;
        let document = Document::parse_text(text.as_bytes()).unwrap();
        assert_eq!(
            document.text(),
            "{\n  \"servers\": {\n    \"b\": {\n      \"url\": \"https://b.example/mcp\",\n      \"state\": \"signed-in\",\n      \"tokens\": {\n        \"access\": \"a\",\n        \"expiresAt\": 1700000000000\n      }\n    }\n  },\n  \"spentRefresh\": {},\n  \"spentAt\": {\n    \"b\": 5\n  }\n}"
        );
    }

    #[test]
    fn one_bad_record_makes_the_document_unreadable() {
        for bad in [
            json!({ "servers": { "a": { "url": "x", "state": "maybe" } } }),
            json!({ "servers": { "a": { "url": "x", "state": "signed-in", "tokens": { "access": "" } } } }),
            json!({ "servers": { "a": { "url": "x", "state": "signed-in", "issuer": null } } }),
            json!({ "servers": [], "spentRefresh": {} }),
            json!({ "spentRefresh": { "a": "" } }),
            json!([]),
        ] {
            assert_eq!(Document::parse(&bad), None, "{bad}");
        }
        assert_eq!(Document::parse(&json!({})), Some(Document::default()));
    }

    #[test]
    fn index_keys_come_first_as_in_javascript() {
        let mut document = Document::default();
        document.mark_spent("b", "t", 1.0);
        document.mark_spent("10", "t", 1.0);
        document.mark_spent("2", "t", 1.0);
        let keys: Vec<String> = document.to_value()["spentRefresh"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys, ["2", "10", "b"]);
    }

    #[test]
    fn removing_keeps_the_order_of_the_rest() {
        let mut document = Document::default();
        for name in ["a", "b", "c"] {
            document.servers.insert(name, Record::needs_sign_in("u"));
        }
        assert!(document.delete("a"));
        assert!(!document.delete("a"));
        let names: Vec<&str> = document.servers.iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["b", "c"]);
    }

    #[test]
    fn the_redirect_port_matches_node() {
        let uri = redirect_uri("https://mcp.example.com/mcp");
        assert!(uri.starts_with("http://127.0.0.1:") && uri.ends_with(CALLBACK_PATH));
        let port: u32 = uri["http://127.0.0.1:".len()..uri.len() - CALLBACK_PATH.len()]
            .parse()
            .unwrap();
        assert!((20_000..40_000).contains(&port));
    }

    #[test]
    fn endpoints_are_https_or_this_computer() {
        assert!(allowed_endpoint("https://auth.example.com/token"));
        assert!(allowed_endpoint("http://127.0.0.1:4100/token"));
        assert!(allowed_endpoint("http://localhost:4100/token"));
        assert!(allowed_endpoint("http://[::1]:4100/token"));
        assert!(!allowed_endpoint("http://auth.example.com/token"));
        assert!(!allowed_endpoint("http://10.0.0.1/token"));
        assert!(!allowed_endpoint("https://user:pw@auth.example.com/token"));
        assert!(!allowed_endpoint("file:///etc/passwd"));
    }

    #[test]
    fn the_client_proof_comes_from_the_record_or_the_configured_app() {
        let mut record = Record::needs_sign_in("u");
        assert_eq!(record_client(&record, None), Client::Missing);
        record.client_id = Some("c".into());
        assert!(matches!(
            record_client(&record, None),
            Client::Auth(form::ClientAuth {
                method: form::Method::None,
                ..
            })
        ));
        record.token_auth = Some(TokenAuth::Basic);
        assert_eq!(record_client(&record, None), Client::Missing);
        let app = |secret: &str| ConfiguredClient {
            client_id: Some("c".into()),
            client_secret: Some(secret.into()),
        };
        assert!(matches!(
            record_client(&record, Some(&app("s"))),
            Client::Auth(form::ClientAuth {
                method: form::Method::Basic,
                ..
            })
        ));
        assert_eq!(
            record_client(&record, Some(&app("vault:abc"))),
            Client::Unsupported
        );
        assert_eq!(
            record_client(
                &record,
                Some(&ConfiguredClient {
                    client_id: Some("other".into()),
                    client_secret: Some("s".into())
                })
            ),
            Client::Missing
        );
    }
}
