//! What moving some bots changes for them, read from this server's own setup. Pinned Node: server/move-changes.ts.

use super::audience::js_trim;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::LazyLock;

const NAMED_MAX: usize = 20;
const TEAMMATE_WINDOW_MS: f64 = 30.0 * 24.0 * 60.0 * 60_000.0;
const LOCAL_NAMES: [&str; 6] = ["localhost", "local", "lan", "home", "internal", "ts.net"];
const OPENING: &str = "(*_~[{<'\"\u{2018}\u{201c}\u{3008}\u{300a}\u{300c}\u{300e}\u{3010}\u{ff08}";

static CONTINUATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\p{L}\p{N}\p{M}_]").expect("continuation pattern"));

fn private_address(host: &str) -> bool {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() == 4
        && parts.iter().all(|part| {
            (1..=3).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit())
        })
    {
        let number = |index: usize| parts[index].parse::<u32>().unwrap_or(0);
        let (a, b) = (number(0), number(1));
        return a == 127
            || a == 10
            || a == 0
            || (a == 172 && (16..=31).contains(&b))
            || (a == 192 && b == 168)
            || (a == 169 && b == 254)
            || (a == 100 && (64..=127).contains(&b));
    }
    let host = host.to_lowercase();
    let hex = |text: &str| text.bytes().all(|byte| byte.is_ascii_hexdigit());
    host == "::1"
        || host == "::"
        || (host.len() >= 5
            && matches!(&host[..2], "fc" | "fd")
            && hex(&host[2..4])
            && host.as_bytes()[4] == b':')
        || (host.len() >= 5
            && host.starts_with("fe")
            && matches!(host.as_bytes()[2], b'8'..=b'9' | b'a'..=b'b')
            && hex(&host[3..4])
            && host.as_bytes()[4] == b':')
}

/// An address only this computer or its own network reaches (server/cloud-connections.ts addressHere).
pub fn address_here(address: &str) -> bool {
    let Ok(parsed) = url::Url::parse(address) else {
        return true;
    };
    let Some(host) = parsed.host_str() else {
        return true;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    (!host.contains('.') && !host.contains(':'))
        || LOCAL_NAMES.iter().any(|name| {
            host.eq_ignore_ascii_case(name) || host.to_lowercase().ends_with(&format!(".{name}"))
        })
        || private_address(host)
}

fn boundary(text: &[u16], at: usize) -> bool {
    if at == 0 {
        return true;
    }
    let Some(before) = char::from_u32(u32::from(text[at - 1])) else {
        return false;
    };
    (before.is_whitespace() && before != '\u{85}')
        || before == '\u{feff}'
        || OPENING.contains(before)
}

fn units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

/// The ids of the bots among `peers` that a line @-names, as shared/room-mentions.ts resolves them with no pick.
fn mentioned(text: &str, peers: &[&Value]) -> HashSet<String> {
    let mut candidates: Vec<(&Value, Vec<u16>)> = peers
        .iter()
        .filter(|peer| {
            peer["hidden"] != true
                && peer["name"]
                    .as_str()
                    .is_some_and(|name| !js_trim(name).is_empty())
        })
        .map(|peer| {
            (
                *peer,
                units(&peer["name"].as_str().unwrap_or_default().to_lowercase()),
            )
        })
        .collect();
    candidates.sort_by_key(|(peer, _)| {
        std::cmp::Reverse(
            peer["name"]
                .as_str()
                .unwrap_or_default()
                .encode_utf16()
                .count(),
        )
    });
    let text = units(text);
    let mut found = HashSet::new();
    for at in (0..text.len()).filter(|at| text[*at] == u16::from(b'@')) {
        if !boundary(&text, at) {
            continue;
        }
        let hit = candidates.iter().find(|(peer, lowered)| {
            let length = peer["name"]
                .as_str()
                .unwrap_or_default()
                .encode_utf16()
                .count();
            let end = (at + 1 + length).min(text.len());
            let named =
                units(&String::from_utf16_lossy(&text[at + 1..end]).to_lowercase()) == *lowered;
            named && !CONTINUATION.is_match(&String::from_utf16_lossy(&text[end..]))
        });
        let Some((_, lowered)) = hit else {
            continue;
        };
        for (peer, name) in &candidates {
            if name == lowered
                && let Some(id) = peer["id"].as_str()
            {
                found.insert(id.to_owned());
            }
        }
    }
    found
}

fn section(bot: &Value) -> String {
    bot["section"]
        .as_str()
        .map(|text| js_trim(text).to_owned())
        .unwrap_or_default()
}

fn truthy(value: &Value) -> bool {
    super::chats::truthy(Some(value))
}

fn teammates(chosen: &[&Value], all: &[Value], now: f64) -> Vec<String> {
    let going: HashSet<&str> = chosen.iter().filter_map(|bot| bot["id"].as_str()).collect();
    let staying: Vec<&Value> = all
        .iter()
        .filter(|bot| {
            !going.contains(bot["id"].as_str().unwrap_or_default())
                && !truthy(&bot["hidden"])
                && !truthy(&bot["movedTo"])
                && !truthy(&bot["home"])
        })
        .collect();
    let mut picked: HashSet<String> = HashSet::new();
    for bot in chosen {
        let id = bot["id"].as_str().unwrap_or_default();
        for other in &staying {
            let handed = other["tasks"].as_array().is_some_and(|tasks| {
                tasks.iter().any(|task| {
                    task["openedBy"]["botId"] == id
                        && now - task["openedBy"]["at"].as_f64().unwrap_or(0.0)
                            <= TEAMMATE_WINDOW_MS
                })
            });
            if handed && let Some(other) = other["id"].as_str() {
                picked.insert(other.to_owned());
            }
        }
        if let Some(soul) = bot["soul"]
            .as_str()
            .filter(|soul| !js_trim(soul).is_empty())
        {
            picked.extend(mentioned(soul, &staying));
        }
        if truthy(&bot["chiefOfStaff"]) {
            let mut runs: HashSet<String> = HashSet::from([section(bot)]);
            runs.extend(
                bot["managedSections"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|name| {
                        name.as_str()
                            .map(|text| js_trim(text).to_owned())
                            .unwrap_or_default()
                    }),
            );
            for other in &staying {
                if !truthy(&other["chiefOfStaff"])
                    && !truthy(&other["defaultBot"])
                    && runs.contains(&section(other))
                    && let Some(other) = other["id"].as_str()
                {
                    picked.insert(other.to_owned());
                }
            }
        }
    }
    staying
        .iter()
        .filter(|bot| bot["id"].as_str().is_some_and(|id| picked.contains(id)))
        .filter_map(|bot| bot["name"].as_str().map(str::to_owned))
        .take(NAMED_MAX)
        .collect()
}

/// What this server cannot say as Node does.
#[derive(Debug)]
pub struct Unsaid;

/// A bot's engine as the move names it. `Err` where the name would come from an answer this server never asked for.
fn engine_of(
    instances: &serde_json::Map<String, Value>,
    bot: &Value,
) -> Result<Option<String>, Unsaid> {
    let id = bot["modelSelection"]["instanceId"]
        .as_str()
        .unwrap_or_default();
    let Some(entry) = instances.get(id) else {
        return Ok(None);
    };
    let Some(url) = entry["config"]["url"].as_str() else {
        return Ok(None);
    };
    if js_trim(url).is_empty() || !address_here(url) {
        return Ok(None);
    }
    match &entry["displayName"] {
        Value::Null => {}
        Value::String(name) if !js_trim(name).is_empty() => {
            return Ok(Some(js_trim(name).to_owned()));
        }
        Value::String(_) => {}
        _ => return Err(Unsaid),
    }
    let catalog = entry["config"].get("catalog");
    match catalog {
        Some(Value::String(catalog)) if catalog == "ollama" => Ok(Some("Ollama".into())),
        Some(Value::String(catalog)) if catalog == "lmstudio" => Ok(Some("LM Studio".into())),
        Some(_) => Ok(Some(id.to_owned())),
        None => Err(Unsaid),
    }
}

const PERSONAL_SECRETS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".netrc",
    ".git-credentials",
    ".gitconfig",
    ".npmrc",
    ".pypirc",
    ".profile",
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".bash_logout",
    ".zshenv",
    ".zprofile",
    ".zshrc",
    ".zlogin",
    ".zlogout",
    ".claude",
    ".claude.json",
    ".codex",
    ".mozilla",
    ".local/share/keyrings",
    ".local/bin",
    ".config/gh",
    ".config/gcloud",
    ".config/op",
    ".config/git",
    ".config/fish",
    ".config/autostart",
    ".config/systemd",
    ".config/google-chrome",
    ".config/chromium",
    ".config/BraveSoftware",
    ".config/microsoft-edge",
    "Library/Keychains",
    "Library/Cookies",
    "Library/LaunchAgents",
    "Library/Safari",
    "Library/Application Support/Google/Chrome",
    "Library/Application Support/Chromium",
    "Library/Application Support/BraveSoftware",
    "Library/Application Support/Microsoft Edge",
    "Library/Application Support/Firefox",
    "Library/Application Support/Arc",
    ".cua",
    "AppData/Local/Google/Chrome/User Data",
    "AppData/Local/Microsoft/Edge/User Data",
    "AppData/Local/BraveSoftware/Brave-Browser/User Data",
    "AppData/Roaming/Mozilla",
    "AppData/Local/Mozilla",
    "AppData/Roaming/Microsoft/Credentials",
    "AppData/Local/Microsoft/Credentials",
    "AppData/Roaming/Microsoft/Protect",
    "AppData/Roaming/Microsoft/Vault",
    "AppData/Local/Microsoft/Vault",
    "AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Startup",
    "Documents/PowerShell",
    "Documents/WindowsPowerShell",
];

/// JavaScript's `\s`.
const JS_SPACE: &str =
    r"\t-\r \u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";

static HOME_PATH: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    let space = JS_SPACE;
    regex::Regex::new(&format!(
        r#"(?:~|\$HOME|\$\{{HOME\}}|%USERPROFILE%|/Users/[^/{space}"'`]+|/home/[^/{space}"'`]+|[A-Za-z]:\\Users\\[^\\{space}"'`]+)[/\\]([^{space}"'`)\]]+)"#
    ))
    .expect("the home path pattern")
});

/// The places in the person's home a skill's text reads that no lent folder reaches, each as `~/<place>`.
pub fn hidden_folders_in(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for caught in HOME_PATH.captures_iter(text) {
        let rest = caught[1].replace('\\', "/");
        let rest = rest.trim_end_matches(['/', '.', ',', ';', ':']);
        if let Some(place) = PERSONAL_SECRETS.iter().find(|entry| {
            rest == **entry
                || rest
                    .strip_prefix(**entry)
                    .is_some_and(|tail| tail.starts_with('/'))
        }) {
            let place = format!("~/{place}");
            if !found.contains(&place) {
                found.push(place);
            }
        }
    }
    found
}

/// A bot's skill as the facts read it: its name, whether it is on, and its text where that reads back.
pub struct SkillText {
    pub name: String,
    pub enabled: bool,
    pub text: Option<String>,
}

/// The facts of the choice, `Ok(None)` where it names no bot here, and `Err` where this server cannot say as Node does.
pub fn facts(
    bots: &[Value],
    instances: &serde_json::Map<String, Value>,
    ids: &[String],
    now: f64,
    skills_of: &dyn Fn(&str) -> Vec<SkillText>,
) -> Result<Option<Value>, Unsaid> {
    let asked: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let chosen: Vec<&Value> = bots
        .iter()
        .filter(|bot| bot["id"].as_str().is_some_and(|id| asked.contains(id)))
        .collect();
    if chosen.is_empty() {
        return Ok(None);
    }
    let folders: Vec<&str> = chosen
        .iter()
        .filter_map(|bot| {
            bot["cwd"]
                .as_str()
                .map(js_trim)
                .filter(|cwd| !cwd.is_empty())
        })
        .collect();
    let mut engine = None;
    for bot in &chosen {
        if let Some(name) = engine_of(instances, bot)? {
            engine = Some(name);
            break;
        }
    }
    let mut paths: Vec<&str> = Vec::new();
    for folder in &folders {
        if !paths.contains(folder) {
            paths.push(folder);
        }
    }
    let mut skills: Vec<String> = Vec::new();
    let mut hidden: Vec<String> = Vec::new();
    for bot in &chosen {
        for skill in skills_of(bot["id"].as_str().unwrap_or_default()) {
            let Some(text) = skill.text.filter(|text| skill.enabled && !text.is_empty()) else {
                continue;
            };
            let found = hidden_folders_in(&text);
            if found.is_empty() {
                continue;
            }
            if !skills.contains(&skill.name) {
                skills.push(skill.name);
            }
            for folder in found {
                if !hidden.contains(&folder) {
                    hidden.push(folder);
                }
            }
        }
    }
    Ok(Some(json!({
        "folder": folders.first(),
        "folders": folders.len(),
        "paths": paths.iter().take(NAMED_MAX).collect::<Vec<_>>(),
        "engine": engine,
        "tools": [],
        "skills": skills.iter().take(NAMED_MAX).collect::<Vec<_>>(),
        "hidden": hidden.iter().take(NAMED_MAX).collect::<Vec<_>>(),
        "teammates": teammates(&chosen, bots, now),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_here_where_only_this_network_reaches_it() {
        for here in [
            "http://localhost:11434",
            "http://127.0.0.1:1",
            "http://10.1.2.3",
            "http://box",
            "http://x.local",
            "http://192.168.1.2",
            "http://[::1]:8",
            "http://100.64.0.1",
            "not a url",
            "http://a.ts.net",
        ] {
            assert!(address_here(here), "{here}");
        }
        for away in [
            "https://api.example.com",
            "http://8.8.8.8",
            "http://172.32.0.1",
            "http://100.128.0.1",
            "http://[2001:db8::1]",
        ] {
            assert!(!address_here(away), "{away}");
        }
    }

    #[test]
    fn a_mention_starts_at_a_boundary_and_ends_before_a_letter() {
        let ada = json!({"id": "a", "name": "Ada", "hidden": false});
        let ado = json!({"id": "b", "name": "Adonis"});
        let peers = [&ada, &ado];
        assert_eq!(
            mentioned("ask @ada now", &peers),
            HashSet::from(["a".to_owned()])
        );
        assert_eq!(
            mentioned("ask @Adonis", &peers),
            HashSet::from(["b".to_owned()])
        );
        assert!(mentioned("mail x@ada.test", &peers).is_empty());
        assert_eq!(mentioned("(@ada)", &peers).len(), 1);
        assert!(mentioned("@adam", &peers).is_empty());
        assert!(mentioned("/@ada", &peers).is_empty());
    }
}
