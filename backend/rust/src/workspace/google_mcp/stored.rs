//! Whether pinned Node's `parseStoredMcpServer` reads a `mcpServers` entry that is reached by URL and run on this
//! computer: such an entry is one the Google card may own; any other entry under a service's name is "taken".
use omb_backend::js_data::trim;
use serde_json::{Map, Value};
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

/// zod 4.6 measures a string in code points.
fn units(text: &str) -> usize {
    text.chars().count()
}

fn text_within(value: &Value, max: usize) -> Option<&str> {
    value.as_str().filter(|text| units(text) <= max)
}

fn bot_id(text: &str) -> bool {
    units(text) <= 128
        && !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

fn name_ok(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
        && !RESERVED.contains(&name)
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

/// An entry Node reads that is reached by URL and names no computer to run on.
pub(super) fn plain_remote(name: &str, raw: &Value) -> bool {
    let Some(fields) = raw
        .as_object()
        .filter(|fields| name_ok(name) && !fields.contains_key("runsOn"))
    else {
        return false;
    };
    let remote = fields.contains_key("url")
        || matches!(
            fields.get("type").and_then(Value::as_str),
            Some("http" | "sse")
        );
    if !remote || !remote_ok(fields) {
        return false;
    }
    if !fields
        .get("enabled")
        .is_none_or(|enabled| enabled.is_boolean())
    {
        return false;
    }
    let budget_ok = fields.get("resultBudget").is_none_or(|budget| {
        budget
            .as_f64()
            .is_some_and(|budget| budget.fract() == 0.0 && (0.0..=2_000_000.0).contains(&budget))
    });
    let bot_ok = fields
        .get("bot")
        .is_none_or(|bot| text_within(bot, 128).is_some_and(bot_id));
    budget_ok && bot_ok && fields.get("apps").is_none_or(Value::is_boolean)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_remote_entry_node_reads_is_plain_and_the_rest_is_taken() {
        for (name, entry) in [
            ("web", json!({"url": "https://example.com/mcp"})),
            (
                "web-typed",
                json!({"type": "sse", "url": "http://example.com/mcp", "headers": {"X": "a\n"}}),
            ),
            (
                "oauth-scopes",
                json!({"url": "https://example.com", "oauth": {"scopes": ["a"]}}),
            ),
            (
                "own-bot",
                json!({"url": "https://example.com", "bot": "bot-1", "enabled": false, "apps": false, "resultBudget": 5}),
            ),
        ] {
            assert!(plain_remote(name, &entry), "{name}");
        }
        for (name, entry) in [
            (
                "web-credentials",
                json!({"url": "https://u:p@example.com/mcp"}),
            ),
            ("web-ftp", json!({"url": "ftp://example.com/mcp"})),
            (
                "web-header-newline",
                json!({"url": "https://example.com", "headers": {"X": "a\nb"}}),
            ),
            (
                "oauth-no-client",
                json!({"url": "https://example.com", "oauth": {}}),
            ),
            (
                "oauth-redirect",
                json!({"url": "https://example.com", "oauth": {"clientId": "c", "redirectUri": "http://localhost:80/mcp-oauth/callback"}}),
            ),
            (
                "other-computer",
                json!({"url": "https://example.com", "runsOn": {"environmentId": "e", "label": "L"}}),
            ),
            ("typed-stdio", json!({"type": "stdio", "command": "node"})),
            ("command", json!({"command": "npx"})),
            (
                "enabled-text",
                json!({"url": "https://example.com", "enabled": "yes"}),
            ),
            ("extra", json!({"url": "https://example.com", "extra": 1})),
            (
                "budget",
                json!({"url": "https://example.com", "resultBudget": 1.5}),
            ),
            ("agents", json!({"url": "https://example.com"})),
            ("Upper", json!({"url": "https://example.com"})),
            ("text", json!("https://example.com")),
        ] {
            assert!(!plain_remote(name, &entry), "{name}");
        }
    }
}
