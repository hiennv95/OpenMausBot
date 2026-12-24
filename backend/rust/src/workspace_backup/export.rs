//! Export of a stopped or quiesced data folder as the archive Node's `createWorkspaceBackupSnapshot`
//! makes (server/workspace-backup.ts). What Node carries that this does not, it refuses: symbolic
//! links, a Team Cloud's private-thread filter and a followed top-level link.
use super::tar;
use super::{BackupError, MAX_WORKSPACE_BACKUP_BYTES, check_password, seal};
use crate::bot_move_files::{
    LINK_STATE_FILES, excluded, excluded_auth, omitted_from_workspace_backup,
    set_aside_registry_copy, valid_relative,
};
use crate::json_input;
use crate::registry::{Part, read_part};
use regex::Regex;
use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};

const MAX_FILES: usize = 100_000;
const MAX_METADATA: u64 = 16 * 1024 * 1024;
const DATABASES: [(&str, &str, &str); 3] = [
    ("messages.db", "messages-snapshot.db", "message"),
    ("runtime.db", "runtime-snapshot.db", "runtime"),
    ("bursts.db", "bursts-snapshot.db", "swarm"),
];
const LEGACY_SIDECARS: [&str; 2] = ["bursts.db-wal", "bursts.db-shm"];
const EXCLUSIONS: [&str; 7] = [
    "Device pairing, server identity, live leases and runtime files (existing destination identities are preserved).",
    "Saved credentials, provider and MCP connections, managed provider login homes and browser login profiles are not transferred. Destination connections are preserved; reconnect on a new device.",
    "Downloaded tools and caches (they can be installed again), and recorded browser step screenshots (export them from a conversation to keep them).",
    "Installed dependency folders (node_modules, Python virtual environments), Python bytecode caches, browser profile folders, symbolic links inside conversation work folders, and links in bot folders to nothing or to outside this backup; reinstall or recreate them in the project.",
    "External project folders, CLI login homes, browser session homes, OS keychains, companion devices and other servers.",
    "VM/container disk layers and remote cloud data; durable files inside this workspace are included.",
    "Waits bots set up: they end within a week, so ask the bot again after restoring.",
];
const WARNINGS: [&str; 3] = [
    "Stop external editors and managed desktops before exporting; files written outside this server cannot be frozen by the backup gate.",
    "Conversation text and user files are not redacted and may contain secrets you pasted. Keep the encrypted backup private.",
    "Restoring pauses routines, webhooks and calendar calls, ends every wait, and does not resume pending delegations, queued chat messages or queued runs. Definitions and historical receipts are retained; review before enabling them again.",
];

pub struct ExportOptions<'a> {
    pub password: &'a str,
    pub app_version: &'a str,
    pub client_state: Map<String, Value>,
}

pub struct Created {
    pub id: String,
    pub path: PathBuf,
    pub summary: Value,
}

pub(super) fn refuse<T>(text: impl Into<String>) -> Result<T, BackupError> {
    Err(BackupError::Refused(text.into()))
}

fn utf16_order(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

pub(super) fn private_json(path: &Path) -> Result<Value, BackupError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > MAX_METADATA {
        return refuse("Workspace backup metadata is too large or is not a regular file.");
    }
    let mut bytes = Vec::new();
    file.take(MAX_METADATA).read_to_end(&mut bytes)?;
    let text = std::str::from_utf8(&bytes).map_err(|e| BackupError::Refused(e.to_string()))?;
    json_input::from_str(text).map_err(|e| BackupError::Refused(e.to_string()))
}

fn write_json(path: &Path, value: &Value) -> Result<(), BackupError> {
    let text = serde_json::to_string(value).map_err(|e| BackupError::Refused(e.to_string()))?;
    if text.len() as u64 > MAX_METADATA {
        return refuse("Workspace backup metadata exceeds the size limit.");
    }
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    out.write_all(text.as_bytes())?;
    out.sync_all()?;
    Ok(())
}

pub(super) struct Copied {
    pub(super) size: u64,
    pub(super) mode: u32,
    pub(super) sha256: String,
}

pub(super) fn hash_file(path: &Path) -> Result<Copied, BackupError> {
    let mut input = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    let mut size = 0;
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        size += count as u64;
        hash.update(&buffer[..count]);
    }
    Ok(Copied {
        size,
        mode: 0o600,
        sha256: format!("{:x}", hash.finalize()),
    })
}

pub(super) fn copy_regular(source: &Path, destination: &Path) -> Result<Copied, BackupError> {
    let changed = || {
        BackupError::Refused(
            "A workspace file changed during backup. Stop its writer and retry.".into(),
        )
    };
    let mut input = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(source)?;
    let before = input.metadata()?;
    if !before.is_file() || before.len() > MAX_WORKSPACE_BACKUP_BYTES {
        return refuse("A workspace file is not regular or exceeds the 50 GB backup limit.");
    }
    let mode = if before.mode() & 0o100 != 0 {
        0o700
    } else {
        0o600
    };
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(destination)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    let mut size = 0u64;
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        size += count as u64;
        if size > before.len() {
            return Err(changed());
        }
        hash.update(&buffer[..count]);
        out.write_all(&buffer[..count])?;
    }
    let after = input.metadata()?;
    let current = fs::symlink_metadata(source)?;
    let stamp = |m: &fs::Metadata| (m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec());
    if size != before.len()
        || stamp(&after) != stamp(&before)
        || current.ino() != before.ino()
        || current.dev() != before.dev()
        || current.file_type().is_symlink()
    {
        return Err(changed());
    }
    out.sync_all()?;
    Ok(Copied {
        size,
        mode,
        sha256: format!("{:x}", hash.finalize()),
    })
}

/// SQLite cannot open a WAL database read-only when no `-shm` file is beside it, as after a clean close, so this one can write.
fn open_source(database: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    Ok(db)
}

fn flipped(database: &Path) -> bool {
    let Ok(db) = open_source(database) else {
        return false;
    };
    let Ok(version) = db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)) else {
        return false;
    };
    if version >= 3 {
        return true;
    }
    let meta = db.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'registry_meta'",
        [],
        |_| Ok(()),
    );
    if meta.is_err() {
        return false;
    }
    let layout = db.query_row(
        "SELECT value FROM registry_meta WHERE key = 'layout'",
        [],
        |r| {
            r.get_ref(0).map(|v| match v {
                rusqlite::types::ValueRef::Text(t) => Some(String::from_utf8_lossy(t).into_owned()),
                _ => None,
            })
        },
    );
    let Ok(Some(mut layout)) = layout else {
        return false;
    };
    if let Ok(Value::String(decoded)) = serde_json::from_str::<Value>(&layout) {
        layout = decoded;
    }
    layout != "json"
}

fn snapshot_database(root: &Path, name: &str, label: &str, to: &Path) -> Result<(), BackupError> {
    let source = root.join(name);
    if fs::symlink_metadata(&source)?.file_type().is_symlink() {
        return refuse(format!("The {label} database must not be a symbolic link."));
    }
    let db = open_source(&source).map_err(|e| BackupError::Refused(e.to_string()))?;
    db.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|e| BackupError::Refused(e.to_string()))?;
    db.execute("VACUUM INTO ?1", [to.to_string_lossy().as_ref()])
        .map_err(|e| BackupError::Refused(e.to_string()))?;
    drop(db);
    let copy = Connection::open(to).map_err(|e| BackupError::Refused(e.to_string()))?;
    copy.query_row("PRAGMA journal_mode = DELETE", [], |_| Ok(()))
        .map_err(|e| BackupError::Refused(e.to_string()))?;
    Ok(())
}

pub(super) fn database_counts(path: &Path) -> Result<(i64, i64), BackupError> {
    if !path.exists() {
        return Ok((0, 0));
    }
    let bad = |e: rusqlite::Error| BackupError::Refused(e.to_string());
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(bad)?;
    let check: String = db
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .map_err(bad)?;
    if check != "ok" {
        return refuse("The message database failed its integrity check.");
    }
    let tables: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('messages', 'thread_state')",
            [],
            |r| r.get(0),
        )
        .map_err(bad)?;
    if tables != 2 {
        return refuse("The backup does not contain a supported message database.");
    }
    db.query_row(
        "SELECT COUNT(DISTINCT thread_id), COUNT(*) FROM messages",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .map_err(bad)
}

fn identifier(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        (1..=128).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    })
}

pub(super) fn count_roster(data: &Path, file: &str) -> Result<usize, BackupError> {
    let path = data.join(file);
    if !path.exists() {
        return Ok(0);
    }
    let Value::Array(items) = private_json(&path)? else {
        return refuse("A workspace roster is not a valid JSON array.");
    };
    let mut ids = std::collections::HashSet::new();
    for item in &items {
        let id = item.get("id");
        if !item.is_object()
            || !id.is_some_and(identifier)
            || !ids.insert(id.and_then(Value::as_str).unwrap_or_default())
        {
            return refuse("A workspace roster contains an invalid or duplicate identifier.");
        }
        if item.get("threadId").is_some_and(|v| !identifier(v)) {
            return refuse("A workspace roster contains an invalid thread identifier.");
        }
        if let Some(tasks) = item.get("tasks") {
            let Some(tasks) = tasks.as_array() else {
                return refuse("A workspace roster contains invalid task records.");
            };
            if !tasks
                .iter()
                .all(|t| t.get("threadId").is_some_and(identifier))
            {
                return refuse("A workspace roster contains invalid task records.");
            }
        }
    }
    Ok(items.len())
}

pub(super) fn local_auth_outside_snapshot(data_dir: &Path) -> Result<(), BackupError> {
    let config = data_dir.join("config.json");
    let config = if config.exists() {
        private_json(&config)?
    } else {
        json!({})
    };
    let instances: Vec<&Value> = config["instances"]
        .as_object()
        .map(|m| m.values().filter(|v| v.is_object()).collect())
        .unwrap_or_default();
    const FIELDS: [&str; 11] = [
        "HOME",
        "USERPROFILE",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "GROK_HOME",
        "KIMI_CODE_HOME",
        "HERMES_HOME",
        "FACTORY_HOME_OVERRIDE",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "LOCALAPPDATA",
    ];
    let real = fs::canonicalize(data_dir)?;
    let check = |value: Option<&str>, field: &str, home: &str| -> Result<(), BackupError> {
        let Some(text) = value.map(str::trim).filter(|t| !t.is_empty()) else {
            return Ok(());
        };
        let expanded = match text.strip_prefix("~/") {
            Some(rest) => Path::new(home).join(rest),
            None => PathBuf::from(text),
        };
        let resolved = fs::canonicalize(&expanded).unwrap_or(expanded);
        if let Ok(rel) = resolved.strip_prefix(&real) {
            let rel = rel.to_string_lossy();
            if rel.is_empty() || !omitted_from_workspace_backup(&rel) {
                return refuse(format!(
                    "Provider authentication storage ({field}) is inside backed-up workspace files. Move that login storage into the excluded providers folder or outside this workspace before backing up or restoring."
                ));
            }
        }
        Ok(())
    };
    let process: HashMap<String, String> = std::env::vars().collect();
    let mut environments = vec![process.clone()];
    for instance in &instances {
        let mut merged = process.clone();
        if let Some(env) = instance["environment"].as_object() {
            for (k, v) in env {
                if let Some(v) = v.as_str() {
                    merged.insert(k.clone(), v.to_owned());
                }
            }
        }
        environments.push(merged);
    }
    for env in &environments {
        let home = env
            .get("HOME")
            .filter(|h| !h.is_empty())
            .or(env.get("USERPROFILE"))
            .cloned()
            .unwrap_or_default();
        for field in FIELDS {
            check(env.get(field).map(String::as_str), field, &home)?;
        }
    }
    for instance in instances {
        if instance["driver"] == "claudeAgent" {
            let mut env = process.clone();
            if let Some(map) = instance["environment"].as_object() {
                for (k, v) in map {
                    if let Some(v) = v.as_str() {
                        env.insert(k.clone(), v.to_owned());
                    }
                }
            }
            let home = env
                .get("HOME")
                .filter(|h| !h.is_empty())
                .or(env.get("USERPROFILE"))
                .cloned()
                .unwrap_or_default();
            check(
                instance["config"]["configDir"].as_str(),
                "config.configDir",
                &home,
            )?;
        }
    }
    Ok(())
}

static LEGACY_MAILBOX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:email\.json\.enc|email-key)(?:$|\.\d+\.[0-9a-f-]+\.tmp$)").unwrap()
});
static THREAD_ROWS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:registry\.db(?:-wal|-shm|-journal)?|registry\.generation|registry-history\.json|registry-stop\.json|bots\.before-rows\.json|groups\.before-rows\.json|registry-backups)$").unwrap()
});

/// `legacyMailboxCredentialPath`.
pub(super) fn legacy_mailbox(path: &str) -> bool {
    LEGACY_MAILBOX.is_match(&path.to_lowercase())
}

/// `threadRowsFile`: the thread rows and their copies, by the top folder entry of a path.
pub(super) fn thread_rows_file(path: &str) -> bool {
    let top = path.split('/').next().unwrap_or_default();
    THREAD_ROWS.is_match(top) || set_aside_registry_copy(top)
}

/// Node's `forbiddenArchivePath`: a spelling that differs only by case from something the backup never carries.
/// The three exemptions are a legacy mailbox file, the thread rows and the bot-link state: a backup carries those.
pub(super) fn forbidden(path: &str) -> bool {
    let folded = path.to_lowercase();
    let top = folded.split('/').next().unwrap_or_default();
    let exempt = LEGACY_MAILBOX.is_match(&folded)
        || THREAD_ROWS.is_match(top)
        || set_aside_registry_copy(top)
        || LINK_STATE_FILES.contains(&top);
    !exempt
        && (excluded(top)
            || excluded_auth(&folded)
            || (path != folded
                && ["config.json", "webhooks.json", "webhooks-events.json"]
                    .contains(&folded.as_str())))
}

type SectionCheck = dyn Fn(&Value) -> Option<Map<String, Value>>;

enum Kind {
    Bool,
    Int(i64, i64),
    Num(f64, f64),
    Text(usize),
    Enum(&'static [&'static str]),
}

use Kind::{Bool, Enum, Int, Num, Text};

const PROFILE: &[(&str, Kind)] = &[
    ("name", Text(usize::MAX)),
    ("email", Text(usize::MAX)),
    ("aboutMe", Text(24_000)),
    ("avatarUrl", Enum(&[""])),
];
const BUDGETS: &[(&str, Kind)] = &[
    ("monthlyUsd", Num(0.0, 1_000_000.0)),
    ("warnAtPercent", Int(1, 100)),
];
const PRICE: &[(&str, Kind)] = &[
    ("inputPerMillion", Num(0.0, 1_000_000.0)),
    ("outputPerMillion", Num(0.0, 1_000_000.0)),
    ("cachedInputPerMillion", Num(0.0, 1_000_000.0)),
];
const ROOMS: &[(&str, Kind)] = &[("turnTimeoutMinutes", Int(1, 1_440))];
const THREADS: &[(&str, Kind)] = &[
    ("maxConcurrentPerBot", Int(1, 16)),
    ("eventLogMaxBytes", Int(256 * 1024, 4 * 1024 * 1024 * 1024)),
    ("eventLogRetentionDays", Int(1, 3650)),
];
const LOCAL_VM: &[(&str, Kind)] = &[
    ("mode", Enum(&["shared", "per-bot", "pool"])),
    ("maxInstances", Int(1, 8)),
    ("idleTimeoutMinutes", Int(5, 1_440)),
    ("preserveInstalledApps", Bool),
    ("memoryGb", Int(2, 128)),
    ("cpus", Int(1, 64)),
];
const FEATURES: &[(&str, Kind)] = &[
    ("skillAuthoring", Bool),
    ("skillReview", Bool),
    ("skillReviewSteps", Int(3, 100)),
    ("showToolCalls", Bool),
    ("browser", Bool),
    ("sharedComputers", Bool),
    ("claudeUserMcp", Bool),
    ("claudeUserSkills", Bool),
    ("llmThreadTitles", Bool),
    ("smartSetupChoices", Bool),
    ("autoRecall", Bool),
    ("skillsLibrary", Bool),
    ("shareLearnedSkills", Enum(&["off", "ask", "auto"])),
    ("roomMemoryCapture", Bool),
    ("parallelRoomJobs", Bool),
    ("acpPlanLines", Bool),
    ("agentsToolBridge", Bool),
    ("continueAfterLimit", Bool),
    ("savedSteps", Bool),
    ("usbPhoneTakeover", Bool),
    ("cloudComputerAutoReplace", Bool),
    ("phonePush", Bool),
    ("skillBurger", Bool),
    ("threadTabs", Bool),
    ("suggestedReplies", Bool),
    ("promotions", Bool),
    ("pointAndAsk", Bool),
];

/// A JSON number JavaScript and serde_json print the same way: an integer, or a fraction in the range both write in plain decimals.
fn plain_number(value: &Value) -> Option<f64> {
    let number = value.as_f64()?;
    let plain = value.is_i64()
        || value.is_u64()
        || (number.fract() != 0.0 && (1e-6..1e15).contains(&number.abs()));
    (plain && number.abs() < 9_007_199_254_740_991.0).then_some(number)
}

fn fits(kind: &Kind, value: &Value) -> bool {
    match kind {
        Bool => value.is_boolean(),
        Int(low, high) => value.as_i64().is_some_and(|n| (*low..=*high).contains(&n)),
        Num(low, high) => plain_number(value).is_some_and(|n| n >= *low && n <= *high),
        Text(limit) => value
            .as_str()
            .is_some_and(|s| s.encode_utf16().count() <= *limit),
        Enum(words) => value.as_str().is_some_and(|s| words.contains(&s)),
    }
}

/// The object in the schema's key order, or None when it has a key the schema does not (Node drops it), a value outside the
/// schema's type or limits, or lacks a required key (the first of `required`).
fn in_form(value: &Value, spec: &[(&str, Kind)], required: usize) -> Option<Map<String, Value>> {
    let fields = value.as_object()?;
    let known = |key: &String| spec.iter().any(|(name, _)| name == key);
    if !fields.keys().all(known) {
        return None;
    }
    let mut out = Map::new();
    for (index, (name, kind)) in spec.iter().enumerate() {
        match fields.get(*name) {
            Some(v) if fits(kind, v) => {
                out.insert((*name).into(), v.clone());
            }
            Some(_) => return None,
            None if index < required => return None,
            None => {}
        }
    }
    Some(out)
}

fn billing_in_form(value: &Value) -> Option<Map<String, Value>> {
    let fields = value.as_object()?;
    if !fields.keys().all(|k| k == "currency" || k == "prices") {
        return None;
    }
    let mut out = Map::new();
    if let Some(currency) = fields.get("currency") {
        let code = currency
            .as_str()
            .filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()))?;
        out.insert("currency".into(), code.into());
    }
    if let Some(prices) = fields.get("prices") {
        let mut kept = Map::new();
        for (model, price) in prices.as_object()? {
            let canonical_index = model.bytes().all(|b| b.is_ascii_digit())
                && (model == "0" || !model.starts_with('0'));
            if !(1..=160).contains(&model.encode_utf16().count())
                || canonical_index
                || model == "__proto__"
            {
                return None;
            }
            kept.insert(model.clone(), Value::Object(in_form(price, PRICE, 2)?));
        }
        out.insert("prices".into(), Value::Object(kept));
    }
    Some(out)
}

/// `threadTitles.model` is dropped by Node's portable config but must still be what the schema accepts.
fn title_model_in_form(model: &Value) -> bool {
    let trimmed = |v: Option<&Value>, max: usize| {
        v.and_then(Value::as_str)
            .is_some_and(|s| s == s.trim() && (1..=max).contains(&s.encode_utf16().count()))
    };
    model.as_object().is_some_and(|m| {
        m.keys().all(|k| k == "instanceId" || k == "model")
            && trimmed(m.get("instanceId"), 200)
            && trimmed(m.get("model"), 500)
            && m["model"].as_str().is_some_and(|s| {
                s.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
                    && s.bytes().all(|b| (0x21..=0x7e).contains(&b))
            })
    })
}

/// `portableWorkspaceConfig` (workspace-backup-policy.ts) keeps nine sections of the parsed config and `threadTitles.followUp`;
/// the parse drops unknown nested fields, fills defaults and checks every value. Rust has no copy of that schema, so it carries a
/// value only when it already is in the schema's own form (type, limits, key order) and refuses every other one: an unknown or
/// secret-looking field, a wrong type, a value out of range, and browser profiles other than none (their stored form is migrated).
pub(super) fn portable_config(config: &Value) -> Result<Value, BackupError> {
    let unsupported = |what: &str| {
        refuse(format!(
            "The Rust backup cannot carry this configuration ({what} is not in the form the app stores); export with the Node server."
        ))
    };
    let Some(config) = config.as_object() else {
        return refuse("Invalid workspace configuration in backup.");
    };
    let mut out = Map::new();
    let sections: [(&str, &SectionCheck); 7] = [
        ("profile", &|v| in_form(v, PROFILE, 0)),
        ("language", &|_| None),
        ("budgets", &|v| in_form(v, BUDGETS, 0)),
        ("billing", &billing_in_form),
        ("rooms", &|v| in_form(v, ROOMS, 1)),
        ("threads", &|v| in_form(v, THREADS, 1)),
        ("localVm", &|v| in_form(v, LOCAL_VM, 0)),
    ];
    for (name, check) in sections {
        let Some(value) = config.get(name) else {
            continue;
        };
        if name == "language" {
            if !value.is_string() {
                return unsupported(name);
            }
            out.insert(name.into(), value.clone());
        } else {
            let Some(kept) = check(value) else {
                return unsupported(name);
            };
            out.insert(name.into(), Value::Object(kept));
        }
    }
    if let Some(features) = config.get("features") {
        let Some(kept) = in_form(features, FEATURES, 0) else {
            return unsupported("features");
        };
        out.insert("features".into(), Value::Object(kept));
    }
    if config
        .get("browserProfiles")
        .is_some_and(|p| p.as_array().is_none_or(|a| !a.is_empty()))
    {
        return unsupported("browserProfiles");
    }
    if config.contains_key("browserProfiles") {
        out.insert("browserProfiles".into(), json!([]));
    }
    if let Some(titles) = config.get("threadTitles") {
        let Some(fields) = titles
            .as_object()
            .filter(|f| f.keys().all(|k| k == "followUp" || k == "model"))
        else {
            return unsupported("threadTitles");
        };
        if fields
            .get("model")
            .is_some_and(|m| !m.is_null() && !title_model_in_form(m))
            || fields.get("followUp").is_some_and(|f| !f.is_boolean())
        {
            return unsupported("threadTitles");
        }
        if let Some(follow) = fields.get("followUp") {
            out.insert("threadTitles".into(), json!({"followUp": follow}));
        }
    }
    Ok(Value::Object(out))
}

fn example_paths(paths: &[String]) -> String {
    format!(
        "{}{}",
        paths.iter().take(3).cloned().collect::<Vec<_>>().join(", "),
        if paths.len() > 3 { ", …" } else { "" }
    )
}

/// A bot folder's `.claude`, `.agents` or `.grok` skills entry that points into that bot's own `skills` folder: the app
/// recreates it when a skill is switched on, so a backup leaves it out (any other link still stops the backup).
fn managed_skill_link(root: &Path, path: &str, from: &Path) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    let [workspaces, bot, hidden, skills, _name] = parts[..] else {
        return false;
    };
    if workspaces != "workspaces"
        || skills != "skills"
        || ![".claude", ".agents", ".grok"].contains(&hidden)
    {
        return false;
    }
    let (Ok(target), Ok(root)) = (fs::canonicalize(from), fs::canonicalize(root)) else {
        return false;
    };
    target
        .strip_prefix(root.join("workspaces").join(bot).join("skills"))
        .is_ok_and(|rest| rest.components().count() >= 1)
}

struct Walk<'a> {
    root: &'a Path,
    snapshot: &'a Path,
    entries: Vec<Value>,
    folded: HashMap<String, String>,
    bytes: u64,
    data_bytes: u64,
    skipped_dependencies: usize,
    skipped_links: usize,
    left_profiles: Vec<String>,
    cancel: &'a AtomicBool,
}

impl Walk<'_> {
    fn directory(&mut self, source: &Path, prefix: &str) -> Result<(), BackupError> {
        let mut names = Vec::new();
        for entry in fs::read_dir(source)? {
            let name = entry?.file_name();
            names.push(name.into_string().map_err(|_| {
                BackupError::Refused("A workspace filename is not valid text.".into())
            })?);
        }
        names.sort_by(|a, b| utf16_order(a, b));
        for name in names {
            stopped(self.cancel)?;
            if prefix.is_empty() && LEGACY_SIDECARS.contains(&name.as_str()) {
                continue;
            }
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            if omitted_from_workspace_backup(&path) {
                continue;
            }
            if forbidden(&path) {
                return refuse(
                    "A workspace filename conflicts with a protected authentication or runtime path.",
                );
            }
            if !valid_relative(&path) {
                return refuse(format!(
                    "Cannot back up a name that cannot be restored on every supported platform, such as one with \":\" or \"\\\", a trailing dot or space, or a Windows device name like CON or AUX; rename it first: {path}"
                ));
            }
            let from = source.join(&name);
            let meta = fs::symlink_metadata(&from)?;
            let kind = meta.file_type();
            if (kind.is_dir() || kind.is_symlink())
                && (name == "node_modules"
                    || fs::symlink_metadata(from.join("pyvenv.cfg")).is_ok_and(|m| m.is_file()))
            {
                self.skipped_dependencies += 1;
                continue;
            }
            if name == "__pycache__" && (kind.is_dir() || kind.is_symlink()) {
                continue;
            }
            if !prefix.is_empty()
                && kind.is_dir()
                && fs::symlink_metadata(from.join("Local State")).is_ok_and(|m| m.is_file())
            {
                self.left_profiles.push(path);
                continue;
            }
            if kind.is_symlink() && managed_skill_link(self.root, &path, &from) {
                self.skipped_links += 1;
                continue;
            }
            if kind.is_symlink() {
                return refuse(format!(
                    "The Rust backup does not carry symbolic links and refuses rather than leave one out silently: {path}"
                ));
            }
            if self.entries.len() >= MAX_FILES {
                return refuse("The workspace exceeds the 100,000-entry backup limit.");
            }
            if let Some(twin) = self.folded.get(&path.to_lowercase()) {
                return refuse(format!(
                    "Cannot back up names that differ only by letter case, which collide on Windows and macOS; rename one first: {twin} and {path}"
                ));
            }
            self.folded.insert(path.to_lowercase(), path.clone());
            let to = self.snapshot.join("data").join(&path);
            if kind.is_dir() {
                fs::DirBuilder::new().mode(0o700).create(&to)?;
                self.entries
                    .push(json!({"path": path, "type": "directory", "size": 0, "mode": 0o700}));
                self.directory(&from, &path)?;
            } else if kind.is_file() {
                self.file(&from, &to, &path, meta.len())?;
            } else {
                return refuse(format!(
                    "Cannot back up special or live runtime file: {path}"
                ));
            }
        }
        Ok(())
    }

    fn file(&mut self, from: &Path, to: &Path, path: &str, size: u64) -> Result<(), BackupError> {
        let data_table = path.strip_prefix("bots/").is_some_and(|rest| {
            rest.split_once('/').is_some_and(|(id, file)| {
                !id.is_empty() && (file == "data.duckdb" || file == "data.duckdb.wal")
            })
        });
        if data_table && self.bytes + size > MAX_WORKSPACE_BACKUP_BYTES {
            return refuse("The workspace exceeds the 50 GB backup limit.");
        }
        let part = match path {
            "bots.json" => Some(Part::Bots),
            "groups.json" => Some(Part::Rooms),
            _ => None,
        };
        let copied = if let Some(part) = part {
            let value = private_json(from)?;
            let marked = value
                .as_array()
                .is_some_and(|items| items.iter().any(|i| i.get("threadsIn").is_some()));
            if marked || flipped(&self.root.join("registry.db")) {
                let merged = read_part(self.root, part)
                    .map_err(|e| BackupError::Refused(format!("{e:?}")))?;
                write_json(to, &merged)?;
                hash_file(to)?
            } else {
                copy_regular(from, to)?
            }
        } else if path == "config.json" {
            let portable = portable_config(&private_json(from)?)?;
            write_json(to, &portable)?;
            hash_file(to)?
        } else if path == "webhooks.json" || path == "webhooks-events.json" {
            let Value::Object(mut value) = private_json(from)? else {
                return refuse("Invalid webhook definitions in workspace backup.");
            };
            if let Some(Value::Array(hooks)) = value.get_mut("webhooks") {
                for hook in hooks.iter_mut().filter_map(Value::as_object_mut) {
                    hook.remove("secretHash");
                    hook.remove("sealedSecret");
                }
            }
            if let Some(Value::Array(deleted)) = value.get_mut("deleted") {
                for webhook in deleted
                    .iter_mut()
                    .filter_map(|e| e.get_mut("webhook"))
                    .filter_map(Value::as_object_mut)
                {
                    webhook.remove("sealedSecret");
                }
            }
            write_json(to, &Value::Object(value))?;
            hash_file(to)?
        } else if let Some((_, snapshot, _)) = DATABASES.iter().find(|(name, _, _)| *name == path) {
            copy_regular(&self.snapshot.join(snapshot), to)?
        } else {
            copy_regular(from, to)?
        };
        self.bytes += copied.size;
        if data_table {
            self.data_bytes += copied.size;
        }
        if self.bytes > MAX_WORKSPACE_BACKUP_BYTES {
            return refuse("The workspace exceeds the 50 GB backup limit.");
        }
        self.entries.push(json!({"path": path, "type": "file", "size": copied.size, "mode": copied.mode, "sha256": copied.sha256}));
        Ok(())
    }
}

fn add_tree(writer: &mut tar::Writer<File>, base: &Path, name: &str) -> io::Result<()> {
    let mut children: Vec<String> = fs::read_dir(base)?
        .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<_>>()?;
    children.sort_by(|a, b| utf16_order(a, b));
    for child in children {
        let path = base.join(&child);
        let archived = format!("{name}/{child}");
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            writer.directory(&archived, meta.permissions().mode() & 0o777)?;
            add_tree(writer, &path, &archived)?;
        } else {
            writer.file(
                &archived,
                meta.permissions().mode() & 0o777,
                meta.len(),
                File::open(&path)?,
            )?;
        }
    }
    Ok(())
}

/// A new private job folder `<root>/.backups/<id>`.
pub(super) fn new_job(root: &Path) -> Result<(String, PathBuf), BackupError> {
    let backups = root.join(".backups");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&backups)?;
    if fs::symlink_metadata(&backups)?.file_type().is_symlink() {
        return refuse("The backup directory must be a real directory, not a symbolic link.");
    }
    fs::set_permissions(&backups, fs::Permissions::from_mode(0o700))?;
    let id = uuid::Uuid::new_v4().to_string();
    let job = backups.join(&id);
    fs::DirBuilder::new().mode(0o700).create(&job)?;
    Ok((id, job))
}

pub(super) const CANCELLED: &str = "The backup worker stopped before completing. Try again.";

fn stopped(cancel: &AtomicBool) -> Result<(), BackupError> {
    if cancel.load(Ordering::Relaxed) {
        return refuse(CANCELLED);
    }
    Ok(())
}

/// Reads of the archive that end once the export is cancelled, so sealing a large one can be stopped.
struct Cancellable<'a, R>(R, &'a AtomicBool);

impl<R: Read> Read for Cancellable<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.1.load(Ordering::Relaxed) {
            return Err(io::Error::other(CANCELLED));
        }
        self.0.read(buf)
    }
}

/// Creates `<data_dir>/.backups/<id>/workspace.ombbackup`. Blocking: call it from `spawn_blocking`.
pub fn create(data_dir: &Path, options: &ExportOptions) -> Result<Created, BackupError> {
    create_cancellable(data_dir, options, &AtomicBool::new(false))
}

/// `create`, ended early with `CANCELLED` (and its job folder removed) once `cancel` is set.
pub fn create_cancellable(
    data_dir: &Path,
    options: &ExportOptions,
    cancel: &AtomicBool,
) -> Result<Created, BackupError> {
    if std::env::var("OMB_CLOUD_ROLE").is_ok_and(|role| role == "team") {
        return refuse(
            "The Rust backup does not filter a Team Cloud's private threads, so it refuses to export one.",
        );
    }
    check_password(options.password)?;
    let root = fs::canonicalize(data_dir)?;
    if fs::symlink_metadata(data_dir)?.file_type().is_symlink() {
        return refuse("The workspace data directory must not be a symbolic link.");
    }
    let top_links = fs::read_dir(&root)?.filter_map(Result::ok).any(|e| {
        e.file_type().is_ok_and(|t| t.is_symlink())
            && !omitted_from_workspace_backup(&e.file_name().to_string_lossy())
    });
    if top_links {
        return refuse("The Rust backup does not follow links at the top of the data folder.");
    }
    local_auth_outside_snapshot(&root)?;
    let (id, job) = new_job(&root)?;
    let made = (|| {
        let snapshot = job.join("snapshot");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(snapshot.join("data"))?;
        for (name, to, label) in DATABASES {
            if root.join(name).exists() {
                snapshot_database(&root, name, label, &snapshot.join(to))?;
            }
        }
        let mut walk = Walk {
            root: &root,
            snapshot: &snapshot,
            entries: Vec::new(),
            folded: HashMap::new(),
            bytes: 0,
            data_bytes: 0,
            skipped_dependencies: 0,
            skipped_links: 0,
            left_profiles: Vec::new(),
            cancel,
        };
        walk.directory(&root, "")?;
        let mut warnings: Vec<String> = WARNINGS.iter().map(|s| (*s).to_owned()).collect();
        if walk.skipped_links > 0 {
            warnings.push(format!(
                "{} managed skill discovery link(s) were omitted and are recreated by the app.",
                walk.skipped_links
            ));
        }
        if walk.skipped_dependencies > 0 {
            warnings.push(format!("{} installed dependency folder(s) (node_modules or Python virtual environments) were omitted; reinstall them in the project after restoring.", walk.skipped_dependencies));
        }
        if !walk.left_profiles.is_empty() {
            warnings.push(format!("{} browser profile folder(s) in bot folders were left out with their sign-ins, cookies and caches; sign in again after restoring: {}.", walk.left_profiles.len(), example_paths(&walk.left_profiles)));
        }
        let data = snapshot.join("data");
        let (threads, messages) = database_counts(&data.join("messages.db"))?;
        let files = walk.entries.iter().filter(|e| e["type"] == "file").count();
        let created = jiff::Timestamp::now()
            .strftime("%Y-%m-%dT%H:%M:%S.%3fZ")
            .to_string();
        let summary = json!({
            "format": "openmaus.workspace-backup", "version": 1, "id": id, "createdAt": created,
            "appVersion": options.app_version, "files": files, "directories": walk.entries.len() - files,
            "bytes": walk.bytes, "bots": count_roster(&data, "bots.json")?, "groups": count_roster(&data, "groups.json")?,
            "threads": threads, "messages": messages, "exclusions": EXCLUSIONS, "warnings": warnings,
        });
        let manifest = json!({"summary": summary, "sourceDataDir": root.to_string_lossy(), "clientState": options.client_state, "entries": walk.entries});
        write_json(&snapshot.join("manifest.json"), &manifest)?;
        let archive = job.join("archive.tar");
        let mut writer = tar::Writer::new(File::create_new(&archive)?);
        let manifest_file = snapshot.join("manifest.json");
        let manifest_size = fs::metadata(&manifest_file)?.len();
        writer.file(
            "manifest.json",
            0o600,
            manifest_size,
            File::open(&manifest_file)?,
        )?;
        writer.directory("data", 0o700)?;
        add_tree(&mut writer, &data, "data")?;
        writer.finish()?.sync_all()?;
        let path = job.join("workspace.ombbackup");
        let mut salt = [0u8; 16];
        let mut iv = [0u8; 12];
        getrandom::fill(&mut salt).map_err(io::Error::other)?;
        getrandom::fill(&mut iv).map_err(io::Error::other)?;
        stopped(cancel)?;
        seal(
            options.password,
            &mut Cancellable(File::open(&archive)?, cancel),
            &path,
            salt,
            iv,
        )?;
        fs::remove_dir_all(&snapshot)?;
        fs::remove_file(&archive)?;
        Ok::<_, BackupError>(Created {
            id: id.clone(),
            path,
            summary,
        })
    })();
    if made.is_err() {
        let _ = fs::remove_dir_all(&job);
    }
    made
}
