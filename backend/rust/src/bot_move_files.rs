//! Which data-folder paths a bot move carries. Security invariant: a path these rules omit (this computer's
//! credentials, keys and sign-ins among them) never leaves with a moving bot.

use regex::Regex;
use std::sync::LazyLock;

pub const MAX_BOT_FILES: usize = 200_000;

const W: &str = "[A-Za-z0-9_]";
const TMP: &str = r"(?:$|\.\d+\.[0-9a-f-]+\.tmp$)";

fn re(pattern: &str) -> Regex {
    Regex::new(&pattern.replace(r"\w", W).replace("{TMP}", TMP)).expect("a fixed pattern")
}

pub const LINK_STATE_FILES: [&str; 5] = [
    "bot-link.json",
    "bot-link-ended.json",
    "bot-link-rooms.json",
    "bot-link-commands.json",
    "bot-link-files",
];

const EXCLUDED: &[&str] = &[
    ".backups",
    "tools",
    "browser",
    "agent-browser-profiles",
    "cache",
    ".cache",
    "tmp",
    ".tmp",
    "dist-native",
    "tunnel-runtime",
    "evidence",
    ".openmausbot-server-child",
    "environment-id",
    "sessions.json",
    "tunnel-account.json",
    "team-computers.json",
    "team-slack-messages.json",
    "team-direct",
    "openmausbot-server.lease",
    "box-create-requests.lock",
    "messages.db-wal",
    "messages.db-shm",
    "runtime.db-wal",
    "runtime.db-shm",
    "registry.db",
    "registry.db-wal",
    "registry.db-shm",
    "registry.db-journal",
    "registry.generation",
    "registry-history.json",
    "bots.before-rows.json",
    "groups.before-rows.json",
    "registry-backups",
    "decider-log",
    "cloud-owner.json",
    "cloud-limits.json",
    "sync",
    "claude-user-skills",
    "box",
    "engine-runs",
    "listen-url.json",
    "engine-launches.json",
    "prepared-threads.json",
    "mcp-lists",
    ".removing",
    "orphan-sweep.json",
    "idle-reclaim.json",
    "engine-homes",
    "waits.json",
    "waits-events.json",
    "data-format.json",
    "doctor-backups",
    "doctor-state.json",
    "backup-stage",
];

static SET_ASIDE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)^(?:bots\.json\.unaccepted-|groups\.json\.unaccepted-|registry\.db\.damaged-|(?:bots\.json|groups\.json|registry\.db|registry\.generation)\.aside-|(?:bots\.json|groups\.json|registry\.db)\.placing-)",
    )
});

static AUTH: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?i)^platform-v1(?:/|$)",
        r"(?i)^automation-queues\.db(?:-journal|-wal|-shm|\.key)?$",
        r"^command-allowlist\.json(?:$|\.\d+\.[0-9a-f-]+\.tmp$)",
        r"^mcp-oauth\.(?:json(?:\.unparsed-\d+)?|sealed(?:\.unreadable-\d+)?){TMP}",
        r"^boat-sign-in\.json{TMP}",
        r"^remote-teammates\.json{TMP}",
        r"^(?:logins\.json\.enc|member-secrets\.json\.enc|logins-key|webhook-key|grok-connector-key){TMP}",
        r"^connected-apps-installation\.json{TMP}",
        r"^team-policy\.json{TMP}",
        r"^people-connections(?:/|$)",
        r"^github(?:/|$)",
        r"(?i)^vm-homes/[a-f0-9]{64}\.(?:folders\.json|cleanup-(?:pending|committed)){TMP}",
        r"^config\.json\.(?:bak\.\d{8}-\d{6}(?:-\d+)?|unreadable-[0-9a-f]{12})(?:\.\d+\.[0-9a-f-]+\.tmp)?$",
        r"^(?:(?:providers|caddy|chrome-profile|\.agent-browser)(?:/|$)|workspace-credentials\.json$|external-runtimes\.json$|browser-engine-key$)",
        r"^(?:config\.json|webhooks\.json|workspace-credentials\.json|external-runtimes\.json|browser-engine-key|sessions\.json|tunnel-account\.json)\.\d+(?:\.[0-9a-f-]+)?\.tmp$",
        r"^(?:vm-home|vm-homes/[^/]+)/\.browser-profiles(?:/|$)",
    ]
    .iter()
    .map(|pattern| re(pattern))
    .collect()
});

static LOWERED_AUTH: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"^(?:email\.json\.enc|email-key|icloud-calendar\.json\.enc|icloud-calendar-key|telegram\.json\.enc|telegram-key){TMP}",
    )
});

static OTHER_OMITTED: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"^(?:hook-tokens(?:/|$)|sessions\.json\.open$|org-library/(?:catalog\.json(?:\.[0-9a-f-]{36}\.tmp)?$|blobs(?:/|$))|bots/[^/]+/data-tmp(?:/|$))",
    )
});

static PLACE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^(?:workspaces/[\w-]{1,128}|task-workspaces/[\w-]{1,128}/[\w-]{1,200})/.")
});

static CARRIED_OTHERWISE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"^workspaces/[\w-]{1,128}/(?:MEMORY\.md$|memory(?:/|$)|skills(?:/|$))|^(?:workspaces/[\w-]{1,128}|task-workspaces/[\w-]{1,128}/[\w-]{1,200})/\.(?:claude|agents|grok)(?:/|$)",
    )
});

static RESERVED: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^(con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\.|$)"));

pub fn excluded_auth(path: &str) -> bool {
    path.split(['/', '\\'])
        .any(|part| part == ".openmausbot-secrets")
        || AUTH.iter().any(|pattern| pattern.is_match(path))
        || LOWERED_AUTH.is_match(&path.to_lowercase())
}

pub fn set_aside_registry_copy(name: &str) -> bool {
    SET_ASIDE.is_match(name)
}

pub fn excluded(name: &str) -> bool {
    EXCLUDED.contains(&name)
        || LINK_STATE_FILES.contains(&name)
        || SET_ASIDE.is_match(name)
        || excluded_auth(name)
        || name.starts_with("openmausbot-server.lease.")
        || name.starts_with("box-create-requests.lock.")
        || (name.starts_with("perm-")
            && name
                .strip_prefix("perm-")
                .and_then(|rest| rest.strip_suffix(".sock"))
                .is_some_and(|middle| {
                    !middle.is_empty()
                        && middle
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
                }))
}

/// A path a workspace backup leaves out.
pub fn omitted_from_workspace_backup(path: &str) -> bool {
    excluded(path.split('/').next().unwrap_or_default())
        || excluded_auth(path)
        || OTHER_OMITTED.is_match(path)
}

/// A relative path that is safe on every computer a backup can go to.
pub fn valid_relative(path: &str) -> bool {
    !path.is_empty()
        && path.encode_utf16().count() <= 4096
        && !path.starts_with('/')
        && !path.contains(['\\', '\0', ':'])
        && path.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.ends_with(['.', ' '])
                && !RESERVED.is_match(part)
        })
}

/// A file at this data-folder path goes with a bot that moves.
pub fn moved_file_path(path: &str) -> bool {
    PLACE.is_match(path)
        && valid_relative(path)
        && !CARRIED_OTHERWISE.is_match(path)
        && !omitted_from_workspace_backup(path)
        && !path.split('/').any(|part| part == "node_modules")
}

/// A listing of bot files looks inside the folder at this data-folder path.
pub fn walks_into(path: &str) -> bool {
    !CARRIED_OTHERWISE.is_match(&format!("{path}/")) && !omitted_from_workspace_backup(path)
}
