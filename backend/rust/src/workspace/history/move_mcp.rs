use omb_backend::js_data::trim;
use serde_json::{Map, Value, json};
use url::Url;

const RESERVED: [&str; 13] = [
    "ogb",
    "computer",
    "agents",
    "composio",
    "data",
    "browser",
    "email",
    "icloudcalendar",
    "device",
    "phone",
    "dweb",
    "openmausbot_connectors",
    "openmausbot_phone",
];
const STDIO_KEYS: [&str; 9] = [
    "type",
    "command",
    "args",
    "env",
    "enabled",
    "resultBudget",
    "runsOn",
    "apps",
    "bot",
];
const REMOTE_KEYS: [&str; 9] = [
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
const OAUTH_KEYS: [&str; 4] = ["clientId", "clientSecret", "scopes", "redirectUri"];

/// The servers Node mounts for one bot: the entries of config.json `mcpServers` that are valid, on, not another
/// computer's and not another bot's, and which of them run a command here. An entry that names a computer to run on
/// is left out whether or not that name is valid, so it is not checked.
pub(super) struct Mounted {
    pub all: Vec<String>,
    pub command: Vec<String>,
}

struct Stored {
    enabled: bool,
    bot: Option<String>,
    command: bool,
}

/// zod 4.6 measures a string in code points.
fn units(text: &str) -> usize {
    text.chars().count()
}

fn text_within(value: &Value, max: usize) -> Option<&str> {
    value.as_str().filter(|text| units(text) <= max)
}

fn word(text: &str, other: &[char]) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || other.contains(&c))
}

fn bot_id(text: &str) -> bool {
    units(text) <= 128 && word(text, &['_', '-'])
}

fn name_ok(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
        && !RESERVED.contains(&name)
}

fn env_ok(name: &str, value: &str) -> bool {
    let mut chars = name.chars();
    let named = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    let reserved = if name == "ELECTRON_RUN_AS_NODE" {
        value != "1"
    } else {
        name.starts_with("OMB_") || name.starts_with("OGB_")
    };
    named && !reserved
}

fn header_ok(name: &str, value: &str) -> bool {
    units(name) <= 128
        && !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+.^_`|~-".contains(c))
        && !trim(value).contains(['\r', '\n'])
}

fn client_id_ok(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| ('\x20'..='\x7e').contains(&c))
}

fn scope_ok(text: &str) -> bool {
    !text.is_empty()
        && text.chars().all(|c| {
            c == '\x21' || ('\x23'..='\x5b').contains(&c) || ('\x5d'..='\x7e').contains(&c)
        })
}

fn redirect_ok(value: &str) -> bool {
    let Ok(url) = Url::parse(value) else {
        return false;
    };
    let loopback = url.scheme() == "http"
        && matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
        && url.port().is_some_and(|port| port >= 1024);
    (url.scheme() == "https" || loopback)
        && url.username().is_empty()
        && url.password().is_none_or(str::is_empty)
        && url.query().is_none_or(str::is_empty)
        && url.fragment().is_none_or(str::is_empty)
        && url.path() == "/mcp-oauth/callback"
}

fn only(fields: &Map<String, Value>, keys: &[&str]) -> bool {
    fields.keys().all(|key| keys.contains(&key.as_str()))
}

fn strings(value: &Value, max_items: usize, max_units: usize) -> Option<Vec<&str>> {
    value
        .as_array()
        .filter(|items| items.len() <= max_items)?
        .iter()
        .map(|item| text_within(item, max_units))
        .collect()
}

fn oauth_ok(value: &Value) -> bool {
    let Some(fields) = value.as_object().filter(|fields| only(fields, &OAUTH_KEYS)) else {
        return false;
    };
    let client = match fields.get("clientId") {
        None => "",
        Some(id) => match text_within(id, usize::MAX).map(trim) {
            Some(id) if units(id) <= 512 && (id.is_empty() || client_id_ok(id)) => id,
            _ => return false,
        },
    };
    let secret = match fields.get("clientSecret") {
        None => false,
        Some(secret) => match text_within(secret, 4_096) {
            Some(secret) if client_id_ok(secret) => true,
            _ => return false,
        },
    };
    let mut scopes: Vec<&str> = Vec::new();
    if let Some(listed) = fields.get("scopes") {
        match strings(listed, 32, 256) {
            Some(listed) if listed.iter().all(|scope| scope_ok(scope)) => {
                for scope in listed {
                    if !scopes.contains(&scope) {
                        scopes.push(scope);
                    }
                }
            }
            _ => return false,
        }
    }
    let redirect = match fields.get("redirectUri") {
        None => "",
        Some(uri) => match text_within(uri, usize::MAX).map(trim) {
            Some(uri) if units(uri) <= 2_048 => uri,
            _ => return false,
        },
    };
    if client.is_empty() {
        return !scopes.is_empty() && !secret && redirect.is_empty();
    }
    redirect.is_empty() || redirect_ok(redirect)
}

fn remote_ok(fields: &Map<String, Value>) -> bool {
    only(fields, &REMOTE_KEYS)
        && fields
            .get("type")
            .is_none_or(|kind| matches!(kind.as_str(), Some("http" | "sse")))
        && fields
            .get("url")
            .and_then(|url| text_within(url, usize::MAX))
            .map(trim)
            .is_some_and(|url| {
                (1..=2_048).contains(&units(url))
                    && Url::parse(url).is_ok_and(|url| {
                        matches!(url.scheme(), "http" | "https")
                            && url.username().is_empty()
                            && url.password().is_none()
                    })
            })
        && fields.get("headers").is_none_or(|headers| {
            headers.as_object().is_some_and(|headers| {
                headers.len() <= 32
                    && headers.iter().all(|(name, value)| {
                        text_within(value, 16_384).is_some_and(|value| header_ok(name, value))
                    })
            })
        })
        && fields.get("oauth").is_none_or(oauth_ok)
}

fn stdio_ok(fields: &Map<String, Value>) -> bool {
    only(fields, &STDIO_KEYS)
        && fields
            .get("type")
            .is_none_or(|kind| kind.as_str() == Some("stdio"))
        && fields
            .get("command")
            .and_then(|command| text_within(command, usize::MAX))
            .map(trim)
            .is_some_and(|command| (1..=1_024).contains(&units(command)))
        && fields
            .get("args")
            .is_none_or(|args| strings(args, 64, 4_096).is_some())
        && fields.get("env").is_none_or(|env| {
            env.as_object().is_some_and(|env| {
                env.len() <= 64
                    && env.iter().all(|(name, value)| {
                        text_within(value, 16_384).is_some_and(|value| env_ok(name, value))
                    })
            })
        })
}

fn stored(name: &str, raw: &Value) -> Option<Stored> {
    let fields = raw
        .as_object()
        .filter(|fields| name_ok(name) && !fields.contains_key("runsOn"))?;
    let remote = fields.contains_key("url")
        || matches!(
            fields.get("type").and_then(Value::as_str),
            Some("http" | "sse")
        );
    let kind_ok = if remote {
        remote_ok(fields)
    } else {
        stdio_ok(fields)
    };
    let enabled = match fields.get("enabled") {
        None => true,
        Some(Value::Bool(on)) => *on,
        Some(_) => return None,
    };
    let budget_ok = fields.get("resultBudget").is_none_or(|budget| {
        budget
            .as_f64()
            .is_some_and(|budget| budget.fract() == 0.0 && (0.0..=2_000_000.0).contains(&budget))
    });
    let bot = match fields.get("bot") {
        None => None,
        Some(bot) => Some(text_within(bot, 128).filter(|bot| bot_id(bot))?.to_owned()),
    };
    (kind_ok && budget_ok && fields.get("apps").is_none_or(Value::is_boolean)).then_some(Stored {
        enabled,
        bot,
        command: !remote,
    })
}

pub(super) fn mounted(config: &Value, bot: &str) -> Mounted {
    let mut here = Mounted {
        all: Vec::new(),
        command: Vec::new(),
    };
    for (name, raw) in config["mcpServers"].as_object().into_iter().flatten() {
        let Some(server) = stored(name, raw) else {
            continue;
        };
        if !server.enabled || server.bot.as_deref().is_some_and(|own| own != bot) {
            continue;
        }
        here.all.push(name.clone());
        if server.command {
            here.command.push(name.clone());
        }
    }
    here
}

/// What each valid server of `mcpServers` keeps secret, as pinned Node's `connectionFingerprints` takes it: a server reached by URL
/// its headers and client secret, a command its environment. `None` where the setting is no record, or an entry names a
/// computer to run on, which is not checked here.
pub(super) fn secrets(config: &Value) -> Option<Vec<(String, Value)>> {
    let servers = match config.get("mcpServers") {
        None => return Some(Vec::new()),
        Some(servers) => servers.as_object()?,
    };
    let mut kept = Vec::new();
    for (name, raw) in servers {
        if raw.get("runsOn").is_some() {
            return None;
        }
        let Some(server) = stored(name, raw) else {
            continue;
        };
        let record = |key: &str| raw.get(key).and_then(Value::as_object).cloned();
        let secret = if server.command {
            json!({"env": record("env").unwrap_or_default()})
        } else {
            let headers: Map<String, Value> = record("headers")
                .unwrap_or_default()
                .into_iter()
                .map(|(name, value)| (name, value.as_str().map(trim).into()))
                .collect();
            json!({"headers": headers, "clientSecret": raw["oauth"].get("clientSecret")})
        };
        kept.push((name.clone(), secret));
    }
    Some(kept)
}

fn names(list: Option<&Value>) -> Option<Vec<&str>> {
    list.and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
}

fn uses<'a>(here: &'a Mounted, list: Option<&[&str]>) -> Vec<&'a str> {
    here.command
        .iter()
        .map(String::as_str)
        .filter(|name| list.is_none_or(|list| list.contains(name)))
        .collect()
}

/// The command servers the bot would use here that it did not use here before (`had`).
pub(super) fn new_command_servers(here: &Mounted, bot: &Value, had: &Value) -> Vec<String> {
    let before = uses(here, names(had.get("mcp")).as_deref());
    uses(here, names(bot.get("mcpServers")).as_deref())
        .into_iter()
        .filter(|name| !before.contains(name))
        .map(str::to_owned)
        .collect()
}

/// The bot's own list of servers without `off`.
pub(super) fn without_servers(here: &Mounted, bot: &Value, off: &[&str]) -> Value {
    let kept: Vec<Value> = match bot.get("mcpServers").and_then(Value::as_array) {
        Some(list) => list.clone(),
        None => here.all.iter().cloned().map(Value::from).collect(),
    };
    Value::Array(
        kept.into_iter()
            .filter(|name| !name.as_str().is_some_and(|name| off.contains(&name)))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn servers(config: Value) -> Mounted {
        mounted(&json!({ "mcpServers": config }), "bot-1")
    }

    #[test]
    fn a_server_that_node_would_skip_is_not_mounted() {
        let here = servers(json!({
            "good": {"command": "npx"},
            "typed": {"type": "stdio", "command": "node", "enabled": true},
            "empty": {"command": "  "},
            "off": {"command": "node", "enabled": false},
            "extra": {"command": "node", "extra": 1},
            "other-computer": {"command": "node", "runsOn": {"environmentId": "e", "label": "L"}},
            "other-bot": {"command": "node", "bot": "bot-2"},
            "own-bot": {"command": "node", "bot": "bot-1"},
            "agents": {"command": "node"},
            "Upper": {"command": "node"},
            "reserved-env": {"command": "node", "env": {"OMB_X": "1"}},
            "web": {"url": "https://example.com/mcp"},
            "web-credentials": {"url": "https://u:p@example.com/mcp"},
            "web-ftp": {"url": "ftp://example.com/mcp"},
            "web-typed": {"type": "sse", "url": "http://example.com/mcp", "headers": {"X": "a\n"}},
            "web-header-newline": {"url": "https://example.com", "headers": {"X": "a\nb"}},
            "oauth-no-client": {"url": "https://example.com", "oauth": {}},
            "oauth-scopes": {"url": "https://example.com", "oauth": {"scopes": ["a"]}},
            "oauth-redirect": {"url": "https://example.com", "oauth": {"clientId": "c", "redirectUri": "http://localhost:80/mcp-oauth/callback"}},
            "text": "npx x",
        }));
        assert_eq!(
            here.all,
            [
                "good",
                "typed",
                "own-bot",
                "web",
                "web-typed",
                "oauth-scopes"
            ]
        );
        assert_eq!(here.command, ["good", "typed", "own-bot"]);
    }

    #[test]
    fn a_command_is_measured_in_code_points() {
        let long = "\u{1F600}".repeat(1_025);
        let fits = "\u{1F600}".repeat(1_024);
        let here = servers(json!({"long": {"command": long}, "fits": {"command": fits}}));
        assert_eq!(here.command, ["fits"]);
    }

    #[test]
    fn only_the_servers_the_bot_did_not_use_before_are_new() {
        let here = servers(
            json!({"a": {"command": "x"}, "b": {"command": "y"}, "c": {"url": "https://e.com"}}),
        );
        let all = |bot: Value, had: Value| new_command_servers(&here, &bot, &had);
        assert_eq!(all(json!({}), json!({"mcp": []})), ["a", "b"]);
        assert_eq!(all(json!({}), json!({"mcp": null})), Vec::<String>::new());
        assert_eq!(
            all(
                json!({"mcpServers": ["b", "c", "z"]}),
                json!({"mcp": ["a"]})
            ),
            ["b"]
        );
        assert_eq!(
            all(json!({"mcpServers": []}), json!({"mcp": []})),
            Vec::<String>::new()
        );
        assert_eq!(
            without_servers(&here, &json!({}), &["a"]),
            json!(["b", "c"])
        );
        assert_eq!(
            without_servers(&here, &json!({"mcpServers": ["a", "z"]}), &["a"]),
            json!(["z"])
        );
    }
}
