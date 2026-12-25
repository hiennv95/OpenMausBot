//! What may answer a Claude permission request without a card in Ask mode: the person's saved command and tool
//! grants and a bot's plain reads of its own files. Each rule matches pinned Node or is stricter.

use crate::workspace::folder;
use omb_backend::{
    template_privacy::{masks_only_google_tokens, redact_credentials},
    workspace_lease::WorkspaceLease,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io,
    path::{Component, Path, PathBuf},
    sync::LazyLock,
};
use uuid::Uuid;

const STORE: &str = "command-allowlist.json";
const MAX_STORE_BYTES: usize = 8 * 1024 * 1024;
const MAX_RULES_PER_BOT: usize = 200;

macro_rules! regex {
    ($pattern:expr) => {{
        static PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).expect("pattern"));
        &*PATTERN
    }};
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct CommandScope {
    pub command: String,
    pub cwd: String,
    pub provider_instance_id: String,
}

impl CommandScope {
    /// Security invariant: the command is never rewritten, and one holding a credential is never saved.
    pub(super) fn checked(command: &str, cwd: &str, instance: &str, held: &[&str]) -> Option<Self> {
        (Self::shaped(command, cwd, instance) && redact_credentials(command, held) == command).then(
            || Self {
                command: command.to_owned(),
                cwd: cwd.to_owned(),
                provider_instance_id: instance.to_owned(),
            },
        )
    }

    /// Pinned Node's checks of a saved rule other than its credential check.
    fn shaped(command: &str, cwd: &str, instance: &str) -> bool {
        let odd = |text: &str| text.chars().any(char::is_control);
        !command.trim().is_empty()
            && command.len() <= 16_384
            && !command
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
            && !cwd.is_empty()
            && cwd.len() <= 4_096
            && !odd(cwd)
            && Path::new(cwd).is_absolute()
            && !cwd.split('/').any(|segment| segment == "..")
            && !instance.is_empty()
            && instance.trim() == instance
            && instance.encode_utf16().count() <= 200
            && !odd(instance)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Store {
    version: u8,
    rules: Vec<Rule>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Rule {
    command: String,
    cwd: String,
    provider_instance_id: String,
    id: String,
    bot_id: String,
    /// A rule pinned Node saved whose command holds a Google access token, which Node keeps and Rust masks.
    /// It is written back unchanged and never grants.
    #[serde(skip)]
    masked: bool,
}

fn bot_id(id: &str) -> bool {
    regex!(r"^[A-Za-z0-9_-]{1,128}$").is_match(id)
}

/// A missing store holds no rules. Any other defect is an error, so a damaged store grants nothing and is never
/// overwritten.
fn load(lease: &WorkspaceLease) -> io::Result<Store> {
    let damaged = || io::Error::new(io::ErrorKind::InvalidData, "invalid command rule store");
    match lease.directory().join(STORE).symlink_metadata() {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(damaged()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(Store {
                version: 1,
                rules: Vec::new(),
            });
        }
        Err(error) => return Err(error),
    }
    let bytes = folder::read(&lease.open_root()?, STORE, MAX_STORE_BYTES)?;
    let mut store: Store = serde_json::from_slice(&bytes)?;
    let mut ids = std::collections::HashSet::new();
    let mut counts = HashMap::new();
    for rule in &store.rules {
        let count = counts.entry(rule.bot_id.as_str()).or_insert(0);
        *count += 1;
        let id_shape =
            regex!(r"^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$");
        if !id_shape.is_match(&rule.id)
            || !ids.insert(rule.id.as_str())
            || !bot_id(&rule.bot_id)
            || *count > MAX_RULES_PER_BOT
            || !CommandScope::shaped(&rule.command, &rule.cwd, &rule.provider_instance_id)
        {
            return Err(damaged());
        }
        if redact_credentials(&rule.command, &[]) != rule.command
            && !masks_only_google_tokens(&rule.command)
        {
            return Err(damaged());
        }
    }
    for rule in &mut store.rules {
        rule.masked = redact_credentials(&rule.command, &[]) != rule.command;
    }
    if store.version != 1 {
        return Err(damaged());
    }
    Ok(store)
}

impl Rule {
    fn covers(&self, bot: &str, scope: &CommandScope) -> bool {
        !self.masked
            && self.bot_id == bot
            && self.command == scope.command
            && self.cwd == scope.cwd
            && self.provider_instance_id == scope.provider_instance_id
    }
}

pub(super) fn command_saved(lease: &WorkspaceLease, bot: &str, scope: &CommandScope) -> bool {
    load(lease).is_ok_and(|store| store.rules.iter().any(|rule| rule.covers(bot, scope)))
}

pub(super) fn save_command(
    lease: &WorkspaceLease,
    bot: &str,
    scope: &CommandScope,
) -> io::Result<()> {
    lease.ensure_current()?;
    let mut store = load(lease)?;
    if store.rules.iter().any(|rule| rule.covers(bot, scope)) {
        return Ok(());
    }
    if !bot_id(bot)
        || store.rules.iter().filter(|rule| rule.bot_id == bot).count() >= MAX_RULES_PER_BOT
    {
        return Err(io::Error::other("a bot may save at most 200 commands"));
    }
    store.rules.push(Rule {
        command: scope.command.clone(),
        cwd: scope.cwd.clone(),
        provider_instance_id: scope.provider_instance_id.clone(),
        id: Uuid::new_v4().to_string(),
        bot_id: bot.to_owned(),
        masked: false,
    });
    let bytes = serde_json::to_vec_pretty(&store)?;
    if bytes.len() > MAX_STORE_BYTES {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    folder::write_private_atomic(&lease.open_root()?, STORE, ".command-allowlist-", &bytes)
}

/// Why pinned Node's `CommandAllowlistStore` would refuse a change, with its status.
pub(in crate::workspace) enum RuleRefusal {
    Unreadable,
    Invalid,
    Full,
    TooLarge,
    Failed,
}

/// A bot's saved rules as pinned Node lists them. A damaged store lists none. Security invariant: a command holding a
/// credential is listed masked.
pub(in crate::workspace) fn listed_commands(lease: &WorkspaceLease, bot: &str) -> Vec<Value> {
    load(lease)
        .map(|store| {
            store
                .rules
                .iter()
                .filter(|rule| rule.bot_id == bot)
                .map(|rule| {
                    let command = if rule.masked {
                        redact_credentials(&rule.command, &[])
                    } else {
                        rule.command.clone()
                    };
                    json!({
                        "command": command,
                        "cwd": rule.cwd,
                        "providerInstanceId": rule.provider_instance_id,
                        "id": rule.id,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Pinned Node's `commandAllowlistCandidate`: an exact scope whose command holds no credential.
pub(in crate::workspace) fn command_candidate(command: &str, cwd: &str, instance: &str) -> bool {
    CommandScope::checked(command, cwd, instance, &[]).is_some()
}

fn store_of(lease: &WorkspaceLease) -> Result<Store, RuleRefusal> {
    lease.ensure_current().map_err(|_| RuleRefusal::Failed)?;
    load(lease).map_err(|_| RuleRefusal::Unreadable)
}

fn write_store(lease: &WorkspaceLease, store: &Store) -> Result<(), RuleRefusal> {
    let bytes = serde_json::to_vec_pretty(store).map_err(|_| RuleRefusal::Failed)?;
    if bytes.len() > MAX_STORE_BYTES {
        return Err(RuleRefusal::TooLarge);
    }
    let root = lease.open_root().map_err(|_| RuleRefusal::Failed)?;
    folder::write_private_atomic(&root, STORE, ".command-allowlist-", &bytes)
        .map_err(|_| RuleRefusal::Failed)
}

/// Pinned Node's `CommandAllowlistStore.add`: the same scope is saved once.
pub(in crate::workspace) fn add_command(
    lease: &WorkspaceLease,
    bot: &str,
    command: &str,
    cwd: &str,
    instance: &str,
) -> Result<(), RuleRefusal> {
    let mut store = store_of(lease)?;
    let scope = CommandScope::checked(command, cwd, instance, &[]).ok_or(RuleRefusal::Invalid)?;
    if !bot_id(bot) {
        return Err(RuleRefusal::Invalid);
    }
    let same = |rule: &Rule| {
        rule.bot_id == bot
            && rule.command == scope.command
            && rule.cwd == scope.cwd
            && rule.provider_instance_id == scope.provider_instance_id
    };
    if store.rules.iter().any(same) {
        return Ok(());
    }
    if store.rules.iter().filter(|rule| rule.bot_id == bot).count() >= MAX_RULES_PER_BOT {
        return Err(RuleRefusal::Full);
    }
    store.rules.push(Rule {
        command: scope.command,
        cwd: scope.cwd,
        provider_instance_id: scope.provider_instance_id,
        id: Uuid::new_v4().to_string(),
        bot_id: bot.to_owned(),
        masked: false,
    });
    write_store(lease, &store)
}

/// Pinned Node's `CommandAllowlistStore.remove`: removing a rule that is not saved changes nothing.
pub(in crate::workspace) fn remove_command(
    lease: &WorkspaceLease,
    bot: &str,
    id: &str,
) -> Result<(), RuleRefusal> {
    let mut store = store_of(lease)?;
    if !bot_id(bot) {
        return Err(RuleRefusal::Invalid);
    }
    let before = store.rules.len();
    store
        .rules
        .retain(|rule| rule.bot_id != bot || rule.id != id);
    if store.rules.len() == before {
        return Ok(());
    }
    write_store(lease, &store)
}

/// The grant key of an exact MCP tool that sends nothing. A server named in `config.json` has no key here, so it
/// asks: its grant is tied to a launch description this dispatch does not mount.
pub(super) fn tool_key(instance: &str, tool: &str, config: &Value) -> Option<String> {
    let (server, name) = tool.strip_prefix("mcp__")?.split_once("__")?;
    let builtin = [
        "composio", "own_apps", "agents", "browser", "data", "device", "email", "dweb",
    ];
    if server.is_empty()
        || name.is_empty()
        || outbound(tool, "")
        || !builtin.contains(&server)
        || config["mcpServers"].get(server).is_some()
        || (server == "agents" && name == "shared_computer")
    {
        return None;
    }
    let digest = Sha256::digest(json!({ "builtin": server }).to_string());
    let fingerprint: String = digest
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Some(format!(
        "provider-tool:{instance}:{server}:{name}:{fingerprint}"
    ))
}

/// What "Allow for this request" covers: a saved-grant tool or one that only reads. Any other tool asks every time.
pub(super) fn turn_key(instance: &str, tool: &str, tool_key: Option<&str>) -> Option<String> {
    if let Some(key) = tool_key {
        return Some(key.to_owned());
    }
    let tool = tool.trim().to_lowercase();
    ["read", "glob", "grep", "list", "ls"]
        .contains(&tool.as_str())
        .then(|| format!("tool:{instance}:{tool}"))
}

/// Whether the key is saved on the conversation or its bot.
pub(super) fn tool_saved(roster: &Value, bot: &str, thread: &str, key: &str) -> bool {
    let Some(bot) = roster
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["id"] == bot)
    else {
        return false;
    };
    let task = bot["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|task| task["threadId"] == thread);
    [Some(bot), task].into_iter().flatten().any(|row| {
        row["alwaysAllow"]
            .as_array()
            .is_some_and(|keys| keys.iter().any(|saved| saved == key))
    })
}

/// Does this tool send something to someone, or move money?
pub(in crate::workspace) fn outbound(tool: &str, summary: &str) -> bool {
    let trimmed = tool.trim();
    let tool = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("other") {
        regex!(r"(?i)^Run\s+(mcp_[A-Za-z0-9_.:-]+)(?-u:\b)")
            .captures(summary.trim())
            .and_then(|found| found.get(1))
            .map_or(tool, |found| found.as_str())
    } else {
        tool
    };
    if tool == "COMPOSIO_PROXY_EXECUTE"
        || tool.ends_with("_COMPOSIO_PROXY_EXECUTE")
        || regex!(r"^mcp__.+__invoke_api_endpoint$|^mcp_.+_invoke_api_endpoint$").is_match(tool)
    {
        return true;
    }
    if regex!(
        r"^(?:mcp__agents__|mcp_agents_|agents__|agents_)?x_(?:search|user_posts|post|profile)$"
    )
    .is_match(tool)
    {
        return false;
    }
    let tokens = action_tokens(tool);
    let has = |words: &[&str]| tokens.iter().any(|token| words.contains(&token.as_str()));
    if tokens.is_empty() || read_only(tool, &tokens) {
        return false;
    }
    if has(&[
        "SEND",
        "SENDS",
        "REPLY",
        "RESPOND",
        "FORWARD",
        "POST",
        "PUBLISH",
        "TWEET",
        "RETWEET",
        "BROADCAST",
        "INVITE",
        "SHARE",
        "REFUND",
        "CHARGE",
        "PAY",
        "PAYOUT",
        "TRANSFER",
        "BUY",
        "PURCHASE",
        "DIAL",
    ]) {
        return true;
    }
    !has(&["DRAFT"])
        && has(&["CREATE", "CREATION", "ADD", "NEW", "MAKE"])
        && has(&[
            "MESSAGE", "COMMENT", "POST", "EMAIL", "MAIL", "INVOICE", "PAYMENT", "REFUND", "REPLY",
            "TWEET", "DM", "CALL",
        ])
}

fn read_only(tool: &str, tokens: &[String]) -> bool {
    let slug = regex!(r"^mcp(?:__|_)(?:composio|own_apps)(?:__|_)").replace(tool, "");
    [
        "GMAIL_FETCH_EMAILS",
        "GMAIL_GET_PROFILE",
        "GMAIL_FETCH_MESSAGE_BY_MESSAGE_ID",
        "GMAIL_FETCH_MESSAGE_BY_THREAD_ID",
        "GOOGLECALENDAR_EVENTS_LIST",
        "GOOGLECALENDAR_EVENTS_GET",
        "GOOGLECALENDAR_FIND_EVENT",
        "GOOGLECALENDAR_LIST_CALENDARS",
    ]
    .contains(&slug.as_ref())
        || tokens.first().is_some_and(|first| {
            [
                "GET", "LIST", "FETCH", "SEARCH", "READ", "FIND", "RETRIEVE", "LOOKUP", "DOWNLOAD",
                "VIEW", "CHECK", "COUNT",
            ]
            .contains(&first.as_str())
        })
}

fn connected_apps(server: &str) -> bool {
    server == "composio" || server == "own_apps"
}

fn action_tokens(name: &str) -> Vec<String> {
    let mut action = name.to_owned();
    if let Some(rest) = name.strip_prefix("mcp__") {
        let mut parts = rest.split("__");
        let server = parts.next().unwrap_or_default();
        action = parts.collect::<Vec<_>>().join("_");
        if connected_apps(server) {
            return action_tokens(&action);
        }
    } else if regex!(r"(?i)^mcp_").is_match(name) {
        if let Some(found) = regex!(r"(?i)^mcp_(?:composio|own_apps)_(.+)$").captures(name) {
            return action_tokens(&found[1]);
        }
        if let Some(found) = regex!(r"(?i)^mcp_([^_]+)_(.+)$").captures(name) {
            if connected_apps(&found[1]) {
                return action_tokens(&found[2]);
            }
            action = found[2].to_owned();
        }
    } else if regex!(r"^(?:[A-Z][A-Z0-9]*|_[A-Z0-9]+)_[A-Z0-9_]+$").is_match(name) {
        let start = usize::from(name.starts_with('_'));
        let cut = name[start..].find('_').map_or(0, |at| start + at + 1);
        action = name[cut..].to_owned();
    }
    regex!(r"([a-z0-9])([A-Z])")
        .replace_all(&action, "${1}_${2}")
        .to_uppercase()
        .split(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit()))
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The files a read tool names, or None for another tool or a search that could reach past its path.
fn read_tool_path<'a>(tool: &str, input: &'a Value) -> Option<&'a str> {
    let path = match tool {
        "Read" => &input["file_path"],
        "NotebookRead" => &input["notebook_path"],
        "Grep" | "LS" => &input["path"],
        "Glob" => {
            let pattern = input["pattern"].as_str()?;
            if pattern.split(['/', '\\']).any(|part| part == "..") || pattern.starts_with('/') {
                return None;
            }
            &input["path"]
        }
        _ => return None,
    };
    path.as_str().filter(|path| path.starts_with('/'))
}

/// Whether this request only reads the bot's own SOUL.md, folder and conversation folders: a read tool's path, or a
/// plain reading command run in `cwd`. Security invariant: every path is inside them once its links are followed.
pub(super) fn reads_own_files(
    data: &Path,
    bot: &str,
    tool: &str,
    input: &Value,
    cwd: Option<&str>,
) -> bool {
    if !bot_id(bot) {
        return false;
    }
    let roots: Vec<_> = [
        data.join("workspaces").join(bot),
        data.join("task-workspaces").join(bot),
        data.join("bots").join(bot).join("SOUL.md"),
    ]
    .iter()
    .filter_map(|root| root.canonicalize().ok())
    .collect();
    let (paths, cwd) = if let Some(path) = read_tool_path(tool, input) {
        (vec![path.to_owned()], "/")
    } else {
        let command = input["command"].as_str().filter(|_| tool == "Bash");
        let (Some(paths), Some(cwd)) = (command.and_then(read_only_paths), cwd) else {
            return false;
        };
        (paths, cwd)
    };
    let inside = |path: PathBuf| {
        path.canonicalize()
            .is_ok_and(|full| roots.iter().any(|root| inside_root(&full, root)))
    };
    paths.iter().all(|path| {
        let path = Path::new(cwd).join(path);
        // Node resolves `..` by spelling; a shell climbs from where a link leads. Both must stay inside.
        inside(lexical(&path)) && inside(path)
    })
}

/// Node's test, which also puts a name that merely begins with `..` outside.
fn inside_root(path: &Path, root: &Path) -> bool {
    path.strip_prefix(root)
        .is_ok_and(|rest| !rest.as_os_str().as_encoded_bytes().starts_with(b".."))
}

/// `.` and `..` resolved by spelling, as Node's `path.resolve` does before links are followed.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            part => out.push(part),
        }
    }
    out
}

/// Plain words only: no glob, variable, substitution, redirection, pipe or second command can be one.
fn words(command: &str) -> Option<Vec<String>> {
    if command.contains(['\0', '\r', '\n']) {
        return None;
    }
    // Only what the shell splits on: any other character belongs to the name it opens.
    let text = command.trim_matches([' ', '\t']);
    let word = regex!(r#"^[ \t]*(?:'([^']*)'|"([^"$`\\!]*)"|([A-Za-z0-9_./~+@%:,=-]+))"#);
    let mut words = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let found = word.captures(&text[at..])?;
        at += found[0].len();
        if !(at == text.len() || text[at..].starts_with([' ', '\t'])) {
            return None;
        }
        // A bare `~` or a leading `=` is the shell's to expand.
        if found
            .get(3)
            .is_some_and(|bare| bare.as_str().contains('~') || bare.as_str().starts_with('='))
        {
            return None;
        }
        words.push(
            found
                .iter()
                .skip(1)
                .flatten()
                .next()
                .map_or("", |part| part.as_str())
                .to_owned(),
        );
    }
    (!words.is_empty()).then_some(words)
}

/// The paths a command reads when it is one of the plain readers, or None when it might do anything else.
fn read_only_paths(command: &str) -> Option<Vec<String>> {
    let parts = words(command)?;
    let (name, rest) = parts.split_first()?;
    let (flags, valued, pattern, script): (&Regex, Option<&Regex>, bool, bool) = match name.as_str()
    {
        "cat" => (regex!(r"^-[nbsvAET]+$"), None, false, false),
        "head" | "tail" => (
            regex!(r"^-(?:[nqv]+|[0-9]+)$"),
            Some(regex!(r"^-[nc]$")),
            false,
            false,
        ),
        "wc" => (regex!(r"^-[lwcmL]+$"), None, false, false),
        "ls" => (regex!(r"^-[laAhRt1SrdFpG]+$"), None, false, false),
        "nl" => (regex!(r"^-[ba]+$"), None, false, false),
        "stat" => (regex!(r"^-L$"), None, false, false),
        "grep" => (
            regex!(r"^-(?:[nilcrvwxHhEFsoq]+|-color=never)$"),
            Some(regex!(r"^-[ABCm]$")),
            true,
            false,
        ),
        "rg" => (
            regex!(r"^-(?:[nilcvwxHhFsS]+|-no-heading|-color=never)$"),
            Some(regex!(r"^-[ABCmg]$")),
            true,
            false,
        ),
        "sed" => (regex!(r"^-n$"), None, false, true),
        _ => return None,
    };
    let mut paths = Vec::new();
    let (mut pattern_taken, mut script_taken, mut end_of_flags) = (!pattern, !script, false);
    let mut rest = rest.iter();
    while let Some(word) = rest.next() {
        if !end_of_flags && word == "--" {
            end_of_flags = true;
        } else if !end_of_flags && word.starts_with('-') && word != "-" {
            if valued.is_some_and(|valued| valued.is_match(word)) {
                rest.next()?;
            } else if !flags.is_match(word) {
                return None;
            }
        } else if !script_taken {
            if !regex!(r"^(?:[0-9]+|\$)(?:,(?:[0-9]+|\$))?p$").is_match(word) {
                return None;
            }
            script_taken = true;
        } else if !pattern_taken {
            pattern_taken = true;
        } else if word == "-" {
            return None;
        } else {
            paths.push(word.clone());
        }
    }
    (script_taken && pattern_taken && !paths.is_empty()).then_some(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_command_scope_is_exact_and_holds_no_credential() {
        assert!(CommandScope::checked("echo a\n", "/work", "claude", &[]).is_some());
        for (command, cwd, instance) in [
            (" ", "/work", "claude"),
            ("echo \u{1b}", "/work", "claude"),
            ("export TOKEN=held-value", "/work", "claude"),
            ("echo", "work", "claude"),
            ("echo", "/work/../other", "claude"),
            ("echo", "/work", " claude"),
        ] {
            assert_eq!(
                CommandScope::checked(command, cwd, instance, &["held-value"]),
                None,
                "{command:?} {cwd:?} {instance:?}"
            );
        }
    }

    /// Pinned Node's `redactSecretsInText` keeps a `ya29.` token, so Node can save this command. Rust masks it.
    const NODE_SAVED_YA29: &str = "echo got ya29.a0AfH6SMsynthetic-token-value-1234567890 ok";

    fn store_with(rules: Value) -> (tempfile::TempDir, WorkspaceLease) {
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(
            workspace.path().join(STORE),
            serde_json::to_vec_pretty(&json!({"version": 1, "rules": rules})).unwrap(),
        )
        .unwrap();
        let lease = WorkspaceLease::acquire(workspace.path()).unwrap();
        (workspace, lease)
    }

    #[test]
    fn a_node_saved_rule_rust_masks_grants_nothing_and_keeps_the_store_usable() {
        let rule = |id: &str, command: &str| json!({"command": command, "cwd": "/work", "providerInstanceId": "claude", "id": id, "botId": "bot-1"});
        let ya29 = rule("3f1c2d3e-4a5b-4c6d-8e7f-90a1b2c3d4e5", NODE_SAVED_YA29);
        let (workspace, lease) = store_with(json!([
            ya29.clone(),
            rule("6f1c2d3e-4a5b-4c6d-8e7f-90a1b2c3d4e5", "git status"),
        ]));
        let scope = |command: &str| CommandScope {
            command: command.to_owned(),
            cwd: "/work".to_owned(),
            provider_instance_id: "claude".to_owned(),
        };
        assert!(
            CommandScope::checked(NODE_SAVED_YA29, "/work", "claude", &[]).is_none(),
            "Rust never saves or matches a command it masks"
        );
        assert!(command_saved(&lease, "bot-1", &scope("git status")));
        assert!(!command_saved(&lease, "bot-1", &scope(NODE_SAVED_YA29)));
        save_command(&lease, "bot-1", &scope("cargo check")).unwrap();
        let saved: Value =
            serde_json::from_slice(&std::fs::read(workspace.path().join(STORE)).unwrap()).unwrap();
        let rules = saved["rules"].as_array().unwrap();
        assert_eq!(rules.len(), 3);
        assert_eq!(rules[0], ya29, "Node's rule is kept as Node wrote it");
        assert!(command_saved(&lease, "bot-1", &scope("cargo check")));
    }

    /// Each verdict was read from pinned Node's `redactSecretsInText` (`same` means Node saves the command).
    #[test]
    fn only_a_bare_google_token_is_a_credential_node_saves() {
        for (command, node_saves) in [
            (NODE_SAVED_YA29, true),
            (
                "echo ya29.abc.sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123 ok",
                false,
            ),
            (
                "export TOKEN=ya29.a0AfH6SMsynthetic-token-value-1234567890",
                false,
            ),
            (
                "curl -H 'Authorization: Bearer ya29.a0AfH6SMsynthetic-token-value-1234567890' https://x.test",
                false,
            ),
        ] {
            assert_eq!(masks_only_google_tokens(command), node_saves, "{command}");
        }
        assert!(
            !masks_only_google_tokens("git status"),
            "a command holding nothing is not masked"
        );
    }

    #[test]
    fn a_store_node_would_refuse_still_grants_nothing_and_is_never_overwritten() {
        for command in [
            "",
            "echo \u{1b}",
            "export TOKEN=sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789",
            "echo ya29.abc.sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123 ok",
            "export TOKEN=ya29.a0AfH6SMsynthetic-token-value-1234567890",
        ] {
            let (workspace, lease) = store_with(json!([
                {"command": command, "cwd": "/work", "providerInstanceId": "claude",
                 "id": "3f1c2d3e-4a5b-4c6d-8e7f-90a1b2c3d4e5", "botId": "bot-1"},
                {"command": "git status", "cwd": "/work", "providerInstanceId": "claude",
                 "id": "6f1c2d3e-4a5b-4c6d-8e7f-90a1b2c3d4e5", "botId": "bot-1"},
            ]));
            let before = std::fs::read(workspace.path().join(STORE)).unwrap();
            let status = CommandScope::checked("git status", "/work", "claude", &[]).unwrap();
            assert!(!command_saved(&lease, "bot-1", &status), "{command:?}");
            let other = CommandScope::checked("cargo check", "/work", "claude", &[]).unwrap();
            assert!(
                save_command(&lease, "bot-1", &other).is_err(),
                "{command:?}"
            );
            assert_eq!(std::fs::read(workspace.path().join(STORE)).unwrap(), before);
        }
    }

    fn uuid(index: usize) -> String {
        format!("{index:08x}-0000-4000-8000-{index:012x}")
    }

    fn rules(bot: &str, count: usize, from: usize) -> Vec<Value> {
        (from..from + count)
            .map(|index| {
                json!({"command": format!("echo {index}"), "cwd": "/work", "providerInstanceId": "claude",
                       "id": uuid(index), "botId": bot})
            })
            .collect()
    }

    /// Pinned Node's `CommandAllowlistStore` reads each of these as unreadable: no rule grants and none is saved.
    fn assert_damaged(workspace: &tempfile::TempDir, lease: &WorkspaceLease, case: &str) {
        let path = workspace.path().join(STORE);
        let before = std::fs::symlink_metadata(&path).map(|meta| (meta.len(), meta.file_type()));
        let echo = CommandScope::checked("echo 0", "/work", "claude", &[]).unwrap();
        assert!(
            !command_saved(lease, "bot-1", &echo),
            "{case}: a rule granted"
        );
        let other = CommandScope::checked("cargo check", "/work", "claude", &[]).unwrap();
        assert!(
            save_command(lease, "bot-1", &other).is_err(),
            "{case}: saved over it"
        );
        assert_eq!(
            std::fs::symlink_metadata(&path)
                .map(|meta| (meta.len(), meta.file_type()))
                .ok(),
            before.ok(),
            "{case}: changed"
        );
    }

    #[test]
    fn a_missing_store_grants_nothing_and_takes_the_first_rule() {
        let workspace = tempfile::tempdir().unwrap();
        let lease = WorkspaceLease::acquire(workspace.path()).unwrap();
        let echo = CommandScope::checked("echo 0", "/work", "claude", &[]).unwrap();
        assert!(!command_saved(&lease, "bot-1", &echo));
        save_command(&lease, "bot-1", &echo).unwrap();
        assert!(command_saved(&lease, "bot-1", &echo));
        assert!(
            !command_saved(&lease, "bot-2", &echo),
            "a rule is the saving bot's alone"
        );
    }

    #[test]
    fn a_store_node_reads_as_unreadable_is_damaged_in_rust_too() {
        let mut bad_id = rules("bot-1", 1, 0);
        bad_id[0]["id"] = json!("not-a-uuid");
        let mut duplicate = rules("bot-1", 2, 0);
        duplicate[1]["id"] = duplicate[0]["id"].clone();
        let mut bad_bot = rules("bot-1", 1, 0);
        bad_bot[0]["botId"] = json!("bot 1");
        let mut too_many = rules("bot-1", MAX_RULES_PER_BOT, 0);
        too_many.extend(rules("bot-1", 1, MAX_RULES_PER_BOT));
        for (case, rows) in [
            ("bad id", bad_id),
            ("duplicate id", duplicate),
            ("bad bot id", bad_bot),
            ("201 rules for one bot", too_many),
        ] {
            let (workspace, lease) = store_with(json!(rows));
            assert_damaged(&workspace, &lease, case);
        }

        for case in ["symlink", "directory"] {
            let workspace = tempfile::tempdir().unwrap();
            let target = workspace.path().join("elsewhere.json");
            std::fs::write(
                &target,
                serde_json::to_vec(&json!({"version": 1, "rules": rules("bot-1", 1, 0)})).unwrap(),
            )
            .unwrap();
            if case == "symlink" {
                std::os::unix::fs::symlink(&target, workspace.path().join(STORE)).unwrap();
            } else {
                std::fs::create_dir(workspace.path().join(STORE)).unwrap();
            }
            let lease = WorkspaceLease::acquire(workspace.path()).unwrap();
            assert_damaged(&workspace, &lease, case);
        }
    }

    #[test]
    fn each_bot_keeps_at_most_200_rules() {
        let mut rows = rules("bot-1", MAX_RULES_PER_BOT, 0);
        rows.extend(rules("bot-2", MAX_RULES_PER_BOT - 1, MAX_RULES_PER_BOT));
        let (workspace, lease) = store_with(json!(rows));
        let echo = CommandScope::checked("echo 0", "/work", "claude", &[]).unwrap();
        assert!(
            command_saved(&lease, "bot-1", &echo),
            "200 rules for a bot are a valid store"
        );
        let new = CommandScope::checked("cargo check", "/work", "claude", &[]).unwrap();
        assert!(
            save_command(&lease, "bot-1", &new).is_err(),
            "a bot's 201st rule"
        );
        save_command(&lease, "bot-2", &new).unwrap();
        assert!(
            command_saved(&lease, "bot-2", &new),
            "another bot's 200th rule"
        );
        assert!(
            save_command(&lease, "bot 3", &new).is_err(),
            "an invalid bot id"
        );
        let saved: Value =
            serde_json::from_slice(&std::fs::read(workspace.path().join(STORE)).unwrap()).unwrap();
        assert_eq!(
            saved["rules"].as_array().unwrap().len(),
            2 * MAX_RULES_PER_BOT
        );
    }

    #[test]
    fn a_store_may_reach_8_mib_but_not_pass_it() {
        // Every rule pretty-prints to the same size, so the store's size is exact arithmetic.
        let command = |index: usize, pad: usize| {
            format!("echo {index:05} {}{}", "x".repeat(16_000), "y".repeat(pad))
        };
        let row = |index: usize, pad: usize| {
            let mut row = rules(&format!("bot-{}", index / MAX_RULES_PER_BOT), 1, index).remove(0);
            row["command"] = json!(command(index, pad));
            row
        };
        let size = |rows: &[Value]| {
            serde_json::to_vec_pretty(&json!({"version": 1, "rules": rows}))
                .unwrap()
                .len()
        };
        let one = size(&[row(0, 0)]);
        let per_row = size(&[row(0, 0), row(1, 0)]) - one;
        let base = one - per_row;
        let stored = (MAX_STORE_BYTES - base) / per_row - 1;
        let headroom = 16_384 - command(0, 0).len();
        let mut pad = MAX_STORE_BYTES - (base + (stored + 1) * per_row);
        let rows: Vec<Value> = (0..stored)
            .map(|index| {
                let taken = pad.min(headroom);
                pad -= taken;
                row(index, taken)
            })
            .collect();
        assert_eq!(pad, 0);
        let (workspace, lease) = store_with(json!(rows));
        let fits = CommandScope::checked(&command(stored, 0), "/work", "claude", &[]).unwrap();
        save_command(&lease, "bot-x", &fits).unwrap();
        let full = std::fs::read(workspace.path().join(STORE)).unwrap();
        assert_eq!(
            full.len(),
            MAX_STORE_BYTES,
            "a store of exactly 8 MiB is saved"
        );
        assert!(command_saved(&lease, "bot-x", &fits));
        let over = CommandScope::checked(&command(stored + 1, 0), "/work", "claude", &[]).unwrap();
        let refused = save_command(&lease, "bot-x", &over).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::FileTooLarge);
        assert_eq!(std::fs::read(workspace.path().join(STORE)).unwrap(), full);
    }

    #[test]
    fn outbound_names_ask_and_reads_do_not() {
        for tool in [
            "mcp__mail__send_message",
            "mcp__composio__GMAIL_SEND_EMAIL",
            "COMPOSIO_PROXY_EXECUTE",
            "mcp__telnyx__invoke_api_endpoint",
            "createComment",
        ] {
            assert!(outbound(tool, ""), "{tool}");
        }
        for tool in [
            "Bash",
            "mcp__reddit__get_post",
            "mcp__agents__x_post",
            "mcp__mail__create_email_draft",
        ] {
            assert!(!outbound(tool, ""), "{tool}");
        }
        assert!(outbound("other", "Run mcp_mail_send_message"));
    }

    #[test]
    fn only_built_in_tools_that_send_nothing_have_a_grant_key() {
        let config = json!({"mcpServers": {"email": {}}});
        assert!(
            tool_key("claude", "mcp__data__list_tables", &config)
                .unwrap()
                .starts_with("provider-tool:claude:data:list_tables:")
        );
        for tool in [
            "Bash",
            "mcp__email__list",
            "mcp__custom__list",
            "mcp__data__send_row",
            "mcp__agents__shared_computer",
        ] {
            assert_eq!(tool_key("claude", tool, &config), None, "{tool}");
        }
    }

    #[test]
    fn own_file_reads_stay_inside_the_bot_folders() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().canonicalize().unwrap();
        let own = data.join("workspaces/bot");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("note.md"), "note").unwrap();
        std::fs::write(data.join("secret"), "secret").unwrap();
        std::os::unix::fs::symlink(data.join("secret"), own.join("link")).unwrap();
        let cwd = own.to_str().unwrap().to_owned();
        let reads =
            |tool: &str, input: Value| reads_own_files(&data, "bot", tool, &input, Some(&cwd));
        assert!(reads("Bash", json!({"command": "cat note.md"})));
        assert!(reads("Bash", json!({"command": "grep -n 'no te' note.md"})));
        assert!(reads("Read", json!({"file_path": own.join("note.md")})));
        std::fs::create_dir(data.join("outside")).unwrap();
        std::os::unix::fs::symlink(data.join("outside"), own.join("away")).unwrap();
        std::fs::write(data.join("note.md"), "other").unwrap();
        for command in [
            "cat away/../note.md",
            "cat link",
            "cat ../../secret",
            "cat note.md > copy",
            "cat note.md; id",
            "cat $HOME/note.md",
            "rm note.md",
            "rg --pre sh x note.md",
            "sed -i s/a/b/ note.md",
            "cat",
        ] {
            assert!(!reads("Bash", json!({"command": command})), "{command}");
        }
        assert!(!reads("Read", json!({"file_path": data.join("secret")})));
        assert!(!reads("Glob", json!({"path": own, "pattern": "../*"})));
        assert!(!reads("Write", json!({"file_path": own.join("note.md")})));
    }

    #[test]
    fn a_reading_command_keeps_every_character_the_shell_reads() {
        for edge in ['\u{85}', '\u{a0}', '\u{2003}', '\u{feff}', '\u{b}', '\u{c}'] {
            assert_eq!(words(&format!("cat note.md{edge}")), None, "{edge:?}");
            assert_eq!(words(&format!("{edge}cat note.md")), None, "{edge:?}");
        }
        assert_eq!(words(" \tcat note.md \t").unwrap(), ["cat", "note.md"]);
    }

    #[test]
    fn a_name_beginning_with_two_dots_is_outside_as_node_reads_it() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().canonicalize().unwrap();
        let own = data.join("workspaces/bot");
        std::fs::create_dir_all(own.join("..notes")).unwrap();
        std::fs::create_dir_all(own.join("sub")).unwrap();
        for file in ["..notes.md", "..notes/a", "sub/..b"] {
            std::fs::write(own.join(file), "note").unwrap();
        }
        let reads = |command: &str| {
            reads_own_files(
                &data,
                "bot",
                "Bash",
                &json!({"command": command}),
                own.to_str(),
            )
        };
        assert!(!reads("cat ..notes.md"));
        assert!(!reads("cat ..notes/a"));
        assert!(reads("cat sub/..b"));
    }
}
