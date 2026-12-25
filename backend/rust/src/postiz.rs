//! The Apps card's Postiz connection as pinned Node computes it (server/postiz/connection.ts, server/postiz/service.ts,
//! the remote-entry half of server/mcp-registry.ts parseStoredMcpServer). Security: a saved key is only ever matched to
//! the key endpoint at the address it was saved for, and nothing here returns a key or a token.
use crate::js_data::trim;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;
use url::Url;

/// Postiz Cloud's backend (shared/postiz.ts).
pub const CLOUD: &str = "https://api.postiz.com";
pub const SERVER: &str = "postiz";
const SIGN_IN_PATH: &str = "/mcp-oauth-dynamic";
const KEY_PATH: &str = "/mcp";
const LOOPBACK: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];

pub const TAKEN: &str = "An MCP server named postiz is already set up in MCP servers. Remove it there to connect Postiz here.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressRefusal {
    Https,
    NoCredentials,
    NoQuery,
    LocalHttp,
    UseHttps,
    ContainsKey,
}

impl AddressRefusal {
    pub fn key(self) -> &'static str {
        match self {
            Self::Https => "serverError.postiz.addressHttps",
            Self::NoCredentials => "serverError.postiz.addressNoCredentials",
            Self::NoQuery => "serverError.postiz.addressNoQuery",
            Self::LocalHttp => "serverError.postiz.addressLocalHttp",
            Self::UseHttps => "serverError.postiz.addressUseHttps",
            Self::ContainsKey => "serverError.postiz.addressContainsKey",
        }
    }

    pub fn text(self) -> &'static str {
        match self {
            Self::Https => "Enter your Postiz server's address, starting with https://.",
            Self::NoCredentials => "Leave any user name or password out of the Postiz address.",
            Self::NoQuery => "Enter the Postiz address without anything after ? or #.",
            Self::LocalHttp => {
                "Use an https:// address. Plain http:// works only for a Postiz server on this computer."
            }
            Self::UseHttps => "Use your Postiz server's https:// address.",
            Self::ContainsKey => {
                "That address has a key in it. Enter the server address alone, and paste the key in its own box."
            }
        }
    }
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

fn has_credentials(url: &Url) -> bool {
    !url.username().is_empty() || url.password().is_some_and(|password| !password.is_empty())
}

/// WHATWG `search` and `hash` are empty for a bare `?` or `#`.
fn has_query_or_hash(url: &Url) -> bool {
    url.query().is_some_and(|query| !query.is_empty())
        || url.fragment().is_some_and(|fragment| !fragment.is_empty())
}

fn loopback_host(url: &Url) -> bool {
    url.host_str().is_some_and(|host| LOOPBACK.contains(&host))
}

/// `postizCloud`. Node also takes an https stand-in or a path; this backend takes only `http://127.0.0.1:<port>`.
pub fn cloud(override_url: Option<&str>) -> String {
    static STAND_IN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^http://127\.0\.0\.1:[1-9][0-9]{0,4}$").expect("stand-in pattern")
    });
    match override_url.map(trim) {
        Some(stand_in) if STAND_IN.is_match(stand_in) => stand_in.to_owned(),
        _ => CLOUD.to_owned(),
    }
}

pub fn sign_in_url(cloud: &str) -> String {
    format!("{cloud}{SIGN_IN_PATH}")
}

pub fn key_url(address: &str) -> String {
    format!("{address}{KEY_PATH}")
}

/// `postizAddress`: https anywhere, plain http only to this computer when `loopback`.
pub fn address(input: Option<&str>, loopback: bool, cloud: &str) -> Result<String, AddressRefusal> {
    static KEYED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"/(?:mcp|sse)/[^/]+$").expect("keyed path pattern"));
    static MCP_SUFFIX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"/mcp(?:-oauth(?:-[a-z]+)?)?$").expect("mcp suffix pattern"));
    let raw = trim(input.unwrap_or_default());
    if raw.is_empty() {
        return Ok(cloud.to_owned());
    }
    let url = Url::parse(raw).map_err(|_| AddressRefusal::Https)?;
    if url.scheme() != "https" && url.scheme() != "http" {
        return Err(AddressRefusal::Https);
    }
    if has_credentials(&url) {
        return Err(AddressRefusal::NoCredentials);
    }
    if has_query_or_hash(&url) {
        return Err(AddressRefusal::NoQuery);
    }
    if url.scheme() == "http" && !(loopback && loopback_host(&url)) {
        return Err(if loopback {
            AddressRefusal::LocalHttp
        } else {
            AddressRefusal::UseHttps
        });
    }
    let path = url.path().trim_end_matches('/');
    if KEYED.is_match(path) {
        return Err(AddressRefusal::ContainsKey);
    }
    Ok(format!(
        "{}{}",
        url.origin().ascii_serialization(),
        MCP_SUFFIX.replace(path, "")
    ))
}

/// `savedPostizAddress`: the address a saved key belongs to.
pub fn saved_address(postiz: &Value, cloud: &str) -> String {
    let url = match postiz.get("url") {
        None | Some(Value::Null) => None,
        Some(Value::String(url)) => Some(url.as_str()),
        Some(_) => return cloud.to_owned(),
    };
    address(url, true, cloud).unwrap_or_else(|_| cloud.to_owned())
}

/// `new URL(address).host`.
pub fn host_of(address: &str) -> String {
    match Url::parse(address) {
        Ok(url) => match (url.host_str(), url.port()) {
            (Some(host), Some(port)) => format!("{host}:{port}"),
            (Some(host), None) => host.to_owned(),
            _ => String::new(),
        },
        Err(_) => address.to_owned(),
    }
}

/// A stored remote MCP entry, as much of it as the card reads.
#[derive(Debug, PartialEq, Eq)]
pub struct Remote {
    pub http: bool,
    pub url: String,
    pub headers_blank: bool,
    pub oauth: bool,
    pub enabled: bool,
}

fn optional<'a>(record: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    record.get(key)
}

fn ok_bool(value: Option<&Value>) -> bool {
    value.is_none_or(Value::is_boolean)
}

/// `parseStoredMcpServer(name, raw)` for an entry that looks remote: None for a command entry or one it refuses.
pub fn stored_remote(raw: &Value) -> Option<Remote> {
    static HEADER_NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[!#$%&'*+.^_`|~0-9A-Za-z-]{1,128}$").expect("header name pattern")
    });
    static ENVIRONMENT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[\w-]{1,128}$").expect("environment id pattern"));
    static BOT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{1,128}$").expect("bot id pattern"));
    let record = raw.as_object()?;
    let kind = record.get("type").and_then(Value::as_str);
    if !(record.contains_key("url") || matches!(kind, Some("http" | "sse"))) {
        return None;
    }
    const KEYS: [&str; 9] = [
        "type",
        "url",
        "headers",
        "oauth",
        "enabled",
        "resultBudget",
        "runsOn",
        "apps",
        "bot",
    ];
    if record.keys().any(|key| !KEYS.contains(&key.as_str())) {
        return None;
    }
    let http = match optional(record, "type") {
        None => true,
        Some(Value::String(kind)) if kind == "http" => true,
        Some(Value::String(kind)) if kind == "sse" => false,
        Some(_) => return None,
    };
    let url = trim(record.get("url")?.as_str()?);
    if !(1..=2_048).contains(&units(url)) {
        return None;
    }
    let mut headers_blank = true;
    if let Some(headers) = optional(record, "headers") {
        let headers = headers.as_object()?;
        if headers.len() > 32 {
            return None;
        }
        for (name, value) in headers {
            let value = value.as_str()?;
            if units(value) > 16_384 {
                return None;
            }
            let value = trim(value);
            if !HEADER_NAME.is_match(name) || value.contains(['\r', '\n']) {
                return None;
            }
            headers_blank &= value.is_empty();
        }
    }
    let oauth = match optional(record, "oauth") {
        None => false,
        Some(Value::Object(_)) => true,
        Some(_) => return None,
    };
    if !ok_bool(optional(record, "enabled")) || !ok_bool(optional(record, "apps")) {
        return None;
    }
    if let Some(budget) = optional(record, "resultBudget") {
        let budget = budget.as_f64()?;
        if budget.fract() != 0.0 || !(0.0..=2_000_000.0).contains(&budget) {
            return None;
        }
    }
    if let Some(runs_on) = optional(record, "runsOn") {
        let runs_on = runs_on.as_object()?;
        let label = trim(runs_on.get("label")?.as_str()?);
        if runs_on.len() != 2
            || !ENVIRONMENT.is_match(runs_on.get("environmentId")?.as_str()?)
            || !(1..=120).contains(&units(label))
        {
            return None;
        }
    }
    if let Some(bot) = optional(record, "bot")
        && !bot.as_str().is_some_and(|bot| BOT.is_match(bot))
    {
        return None;
    }
    let parsed = Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || has_credentials(&parsed) {
        return None;
    }
    Some(Remote {
        http,
        url: url.to_owned(),
        headers_blank,
        oauth,
        enabled: record.get("enabled") != Some(&Value::Bool(false)),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    SignIn,
    Key,
    OldKey,
    Taken,
}

/// `postizEntryMethod`, `taken` where Node answers null.
pub fn entry_method(server: &Remote, postiz: &Value, cloud: &str) -> How {
    if !server.http || !server.headers_blank || server.oauth {
        return How::Taken;
    }
    if server.url == sign_in_url(cloud) {
        return How::SignIn;
    }
    if server.url == key_url(&saved_address(postiz, cloud)) {
        return How::Key;
    }
    match Url::parse(&server.url) {
        Ok(url)
            if url.path().ends_with(KEY_PATH)
                && !has_query_or_hash(&url)
                && !has_credentials(&url) =>
        {
            How::OldKey
        }
        _ => How::Taken,
    }
}

/// The card's entry: absent, refused (`Taken`), or parsed with its method.
pub enum Entry {
    None,
    Taken,
    Card(Remote, How),
}

pub fn entry(config: &Value, cloud: &str) -> Entry {
    let Some(raw) = config
        .get("mcpServers")
        .and_then(|servers| servers.get(SERVER))
    else {
        return Entry::None;
    };
    match stored_remote(raw) {
        Some(server) => {
            let how = entry_method(&server, &config["postiz"], cloud);
            if how == How::Taken {
                Entry::Taken
            } else {
                Entry::Card(server, how)
            }
        }
        None => Entry::Taken,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthState {
    None,
    NeedsSignIn,
    SignedIn,
}

/// `McpOAuthManager.authState(name, url)` read from the plain `mcp-oauth.json` document.
pub fn auth_state(document: &Value, name: &str, url: &str) -> AuthState {
    let Some(record) = document
        .get("servers")
        .and_then(|servers| servers.get(name))
    else {
        return AuthState::None;
    };
    if record.get("url").and_then(Value::as_str) != Some(url) {
        return AuthState::None;
    }
    let tokens = record
        .get("tokens")
        .and_then(|tokens| tokens.get("access"))
        .and_then(Value::as_str)
        .is_some_and(|access| !access.is_empty());
    if record.get("state").and_then(Value::as_str) == Some("signed-in") && tokens {
        AuthState::SignedIn
    } else {
        AuthState::NeedsSignIn
    }
}

/// `status()` on a desktop: no team, no organisation policy, no key refused since start.
pub fn status(config: &Value, key: &str, cloud: &str, auth: impl Fn(&str) -> AuthState) -> Value {
    let address = saved_address(&config["postiz"], cloud);
    let mut status = json!({
        "address": address, "host": host_of(&address), "selfHosted": address != cloud,
        "keySaved": !trim(key).is_empty(), "team": false, "scope": "team",
    });
    let (state, how) = match entry(config, cloud) {
        Entry::Taken => ("taken", Value::Null),
        Entry::None | Entry::Card(_, How::OldKey | How::Taken) => ("not-connected", Value::Null),
        Entry::Card(server, How::SignIn) => (
            match auth(&server.url) {
                AuthState::NeedsSignIn => "needs-sign-in",
                AuthState::SignedIn if server.enabled => "connected",
                _ => "not-connected",
            },
            json!("sign-in"),
        ),
        Entry::Card(server, How::Key) => (
            if !trim(key).is_empty() && server.enabled {
                "connected"
            } else {
                "not-connected"
            },
            json!("key"),
        ),
    };
    status["state"] = json!(state);
    status["how"] = how;
    status
}

/// The card's sign-in entry, still off.
pub fn sign_in_entry(cloud: &str) -> Value {
    json!({ "type": "http", "url": sign_in_url(cloud), "headers": {}, "enabled": false })
}

#[derive(Debug, PartialEq, Eq)]
pub enum KeyCheckInput {
    KeyAlone,
    AddressAsText,
    Ready {
        address: Option<String>,
        key: String,
    },
}

/// The key-check body before any address is read: `{ key, address? }`.
pub fn key_check_input(body: &Value) -> KeyCheckInput {
    let key = body
        .get("key")
        .and_then(Value::as_str)
        .map(trim)
        .unwrap_or_default();
    if key.is_empty() || units(key) > 512 || key.chars().any(crate::js_data::is_whitespace) {
        return KeyCheckInput::KeyAlone;
    }
    let address = match body.get("address") {
        None => None,
        Some(Value::String(address)) => Some(address.clone()),
        Some(_) => return KeyCheckInput::AddressAsText,
    };
    KeyCheckInput::Ready {
        address,
        key: key.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_follow_node() {
        let a = |input: &str, loopback| address(Some(input), loopback, CLOUD);
        assert_eq!(a("", true).as_deref(), Ok(CLOUD));
        assert_eq!(
            a(" https://Postiz.Example.com/api/mcp/ ", true).as_deref(),
            Ok("https://postiz.example.com/api")
        );
        assert_eq!(
            a("https://p.example.com/mcp-oauth-dynamic", true).as_deref(),
            Ok("https://p.example.com")
        );
        assert_eq!(
            a("https://p.example.com:443/", true).as_deref(),
            Ok("https://p.example.com")
        );
        assert_eq!(
            a("http://127.0.0.1:5000", true).as_deref(),
            Ok("http://127.0.0.1:5000")
        );
        assert_eq!(
            a("http://127.0.0.1:5000", false),
            Err(AddressRefusal::UseHttps)
        );
        assert_eq!(
            a("http://p.example.com", true),
            Err(AddressRefusal::LocalHttp)
        );
        assert_eq!(a("ftp://p.example.com", true), Err(AddressRefusal::Https));
        assert_eq!(a("p.example.com", true), Err(AddressRefusal::Https));
        assert_eq!(
            a("https://u:p@p.example.com", true),
            Err(AddressRefusal::NoCredentials)
        );
        assert_eq!(
            a("https://p.example.com/?x=1", true),
            Err(AddressRefusal::NoQuery)
        );
        assert_eq!(
            a("https://p.example.com/?", true).as_deref(),
            Ok("https://p.example.com")
        );
        assert_eq!(
            a("https://p.example.com/mcp/abc123", true),
            Err(AddressRefusal::ContainsKey)
        );
    }

    #[test]
    fn only_an_origin_on_127_0_0_1_replaces_postiz_cloud() {
        assert_eq!(
            cloud(Some("http://127.0.0.1:4100")),
            "http://127.0.0.1:4100"
        );
        assert_eq!(cloud(Some("http://127.0.0.1:4100/x")), CLOUD);
        assert_eq!(cloud(Some("http://localhost:4100")), CLOUD);
        assert_eq!(cloud(Some("http://[::1]:4100")), CLOUD);
        assert_eq!(cloud(Some("https://evil.example")), CLOUD);
        assert_eq!(cloud(None), CLOUD);
    }

    #[test]
    fn entries_the_card_did_not_set_up_are_taken() {
        let config = |entry: Value| json!({ "mcpServers": { "postiz": entry } });
        let card = |config: &Value| match entry(config, CLOUD) {
            Entry::None => "none",
            Entry::Taken => "taken",
            Entry::Card(_, How::SignIn) => "sign-in",
            Entry::Card(_, How::Key) => "key",
            Entry::Card(_, How::OldKey) => "old-key",
            Entry::Card(_, How::Taken) => unreachable!(),
        };
        assert_eq!(card(&json!({})), "none");
        assert_eq!(card(&config(sign_in_entry(CLOUD))), "sign-in");
        assert_eq!(
            card(&config(json!({ "url": "https://api.postiz.com/mcp" }))),
            "key"
        );
        assert_eq!(
            card(&config(json!({ "url": "https://other.example/mcp" }))),
            "old-key"
        );
        assert_eq!(
            card(&config(
                json!({ "url": "https://api.postiz.com/mcp", "headers": { "Authorization": "Bearer x" } })
            )),
            "taken"
        );
        assert_eq!(
            card(&config(
                json!({ "url": "https://api.postiz.com/mcp", "extra": 1 })
            )),
            "taken"
        );
        assert_eq!(card(&config(json!({ "command": "npx" }))), "taken");
        assert_eq!(
            card(&config(
                json!({ "type": "sse", "url": "https://api.postiz.com/mcp" })
            )),
            "taken"
        );
    }

    #[test]
    fn status_reads_the_sign_in_and_the_key() {
        let signed = |state| move |_: &str| state;
        let config = json!({ "mcpServers": { "postiz": { "type": "http", "url": "https://api.postiz.com/mcp-oauth-dynamic", "headers": {}, "enabled": true } } });
        assert_eq!(
            status(&config, "", CLOUD, signed(AuthState::SignedIn))["state"],
            "connected"
        );
        assert_eq!(
            status(&config, "", CLOUD, signed(AuthState::NeedsSignIn))["state"],
            "needs-sign-in"
        );
        assert_eq!(
            status(&config, "", CLOUD, signed(AuthState::None))["state"],
            "not-connected"
        );
        let keyed = json!({ "postiz": { "url": "https://p.example.com" }, "mcpServers": { "postiz": { "url": "https://p.example.com/mcp" } } });
        let answer = status(&keyed, " k ", CLOUD, signed(AuthState::None));
        assert_eq!(
            answer,
            json!({ "address": "https://p.example.com", "host": "p.example.com", "selfHosted": true, "keySaved": true, "team": false, "scope": "team", "state": "connected", "how": "key" })
        );
    }

    #[test]
    fn key_check_bodies() {
        assert_eq!(key_check_input(&json!(null)), KeyCheckInput::KeyAlone);
        assert_eq!(
            key_check_input(&json!({ "key": "a b" })),
            KeyCheckInput::KeyAlone
        );
        assert_eq!(
            key_check_input(&json!({ "key": "k".repeat(513) })),
            KeyCheckInput::KeyAlone
        );
        assert_eq!(
            key_check_input(&json!({ "key": "k", "address": 3 })),
            KeyCheckInput::AddressAsText
        );
        assert_eq!(
            key_check_input(&json!({ "key": " k " })),
            KeyCheckInput::Ready {
                address: None,
                key: "k".into()
            }
        );
    }
}
