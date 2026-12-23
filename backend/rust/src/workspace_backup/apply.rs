//! Installing a staged restore (`commitPendingWorkspaceRestore`, `applyPendingWorkspaceRestore` and
//! `startPendingWorkspaceRestore` of server/workspace-backup.ts and workspace-restore-attempts.ts), with the
//! same files, the same journal (`.backups/restore-journal.json`) and the same safety copy
//! (`.backups/safety-<id>`), so either server finishes or rolls back an apply the other began.
//!
//! Everything is prepared first, under `.backups/<id>/apply/data`, and the folder is touched only after the journal
//! is durable: each old top-level entry moves into the safety copy, then each new one moves in. A start that finds a
//! journal still `applying` moves everything back. Nothing is deleted.
use super::BackupError;
use super::export::{
    copy_regular, legacy_mailbox, local_auth_outside_snapshot, private_json, refuse,
    thread_rows_file,
};
use super::js_json;
use super::paths::RestorePaths;
use super::stage::{Manifest, is_v4, validate_manifest, validate_staged};
use crate::bot_move_files::{LINK_STATE_FILES, excluded, valid_relative};
use regex::Regex;
use rusqlite::{Connection, types::Value as Sql};
use serde_json::{Map, Value, json};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

type R<T> = Result<T, BackupError>;

const MAX_METADATA: u64 = 16 * 1024 * 1024;
const WAITS: [&str; 2] = ["waits.json", "waits-events.json"];
const LIVE_SIDECARS: [&str; 6] = [
    "messages.db-wal",
    "messages.db-shm",
    "runtime.db-wal",
    "runtime.db-shm",
    "bursts.db-wal",
    "bursts.db-shm",
];
pub const RESTORE_START_LIMIT: u64 = 2;
const ROLLED_BACK_TEXT: &str =
    "The workspace restore failed and the previous workspace was recovered.";
const SET_ASIDE_PREFIX: &str = "pending-restore.set-aside-";

static INSTRUCTION_FILE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:bots/[^/]+/SOUL\.md|workspaces/[^/]+/(?:MEMORY\.md|memory/.+\.md))$")
        .expect("a fixed pattern")
});
static MESSAGES_JSON: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^messages-[^/]+\.json$").expect("a fixed pattern"));
static SECRET_HASH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-f0-9]{64}$").expect("a fixed pattern"));

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// `step` is called after each stage of an apply with its name; a test stops the process there. Nothing else is done at a step.
pub struct ApplyOptions<'a> {
    pub checked: bool,
    pub on_checked: &'a dyn Fn(),
    pub step: &'a dyn Fn(&str),
}

impl Default for ApplyOptions<'_> {
    fn default() -> Self {
        Self {
            checked: false,
            on_checked: &|| {},
            step: &|_| {},
        }
    }
}

fn exists(path: &Path) -> bool {
    path.exists()
}

fn entry_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// `path.resolve`, without looking at the disk.
fn resolve(path: &Path) -> io::Result<PathBuf> {
    let mut out = PathBuf::new();
    for part in std::path::absolute(path)?.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    Ok(out)
}

fn folder(path: &Path) -> R<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return refuse("The backup directory must be a real directory, not a symbolic link.");
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn backup_root(data_dir: &Path) -> R<PathBuf> {
    let root = resolve(data_dir)?;
    if root.parent().is_none() {
        return refuse("A filesystem root cannot be a workspace backup target.");
    }
    let meta = fs::symlink_metadata(&root)?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return refuse("The workspace data directory must not be a symbolic link.");
    }
    let path = root.join(".backups");
    folder(&path)?;
    Ok(path)
}

fn job_path(data_dir: &Path, id: &str) -> R<PathBuf> {
    if !is_v4(id) {
        return refuse("Invalid workspace backup identifier.");
    }
    let path = backup_root(data_dir)?.join(id);
    if entry_exists(&path)? {
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return refuse("Unsafe workspace backup job directory.");
        }
    }
    Ok(path)
}

fn fsync_dir(path: &Path) {
    if let Ok(dir) = fs::File::open(path) {
        let _ = dir.sync_all();
    }
}

/// `writeFileAtomic`: a temporary file in the same folder, synced, then renamed over the name.
fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let tmp = PathBuf::from(format!(
        "{}.{}.{}.tmp",
        path.display(),
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let written = (|| {
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)?;
        out.write_all(bytes)?;
        out.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    } else if let Some(parent) = path.parent() {
        fsync_dir(parent);
    }
    written
}

fn write_json(path: &Path, value: &Value) -> R<()> {
    let text = js_json::stringify(value).map_err(|e| {
        BackupError::Refused(format!(
            "Workspace backup metadata cannot be written as Node writes it: {e}."
        ))
    })?;
    if text.len() as u64 > MAX_METADATA {
        return refuse("Workspace backup metadata exceeds the size limit.");
    }
    Ok(write_atomic(path, text.as_bytes(), 0o600)?)
}

fn text_of(value: &Value) -> Option<&str> {
    value.as_str()
}

fn put(map: &mut Map<String, Value>, key: &str, value: Value) {
    map.insert(key.to_owned(), value);
}

fn change_json(prepared: &Path, name: &str, change: impl FnOnce(&mut Value) -> R<()>) -> R<()> {
    let path = prepared.join(name);
    if !exists(&path) {
        return Ok(());
    }
    let mut value = private_json(&path)?;
    change(&mut value)?;
    write_json(&path, &value)
}

fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
    if meta.file_type().is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(from)?, to)
    } else if meta.is_dir() {
        fs::create_dir(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        fs::set_permissions(to, meta.permissions())
    } else if meta.is_file() {
        fs::copy(from, to).map(drop)
    } else {
        Err(io::Error::other(
            "a browser profile folder holds something that is neither a file, a folder nor a link",
        ))
    }
}

/// An older backup's raw WAL goes into its database before the restore installs it.
fn fold_legacy_sidecars(prepared: &Path) -> R<()> {
    let (wal, shm) = (
        prepared.join("bursts.db-wal"),
        prepared.join("bursts.db-shm"),
    );
    if !exists(&wal) && !exists(&shm) {
        return Ok(());
    }
    let _ = fs::remove_file(&shm);
    if exists(&prepared.join("bursts.db")) && exists(&wal) {
        let folded = Connection::open(prepared.join("bursts.db"))
            .and_then(|db| db.query_row("PRAGMA journal_mode = DELETE", [], |_| Ok(())));
        if folded.is_err() {
            return refuse(
                "The backup holds a swarm database that could not be read; it was not restored.",
            );
        }
    }
    let _ = fs::remove_file(&wal);
    Ok(())
}

fn cjk_search_text(text: Option<&str>) -> Option<String> {
    static CJK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[\p{Han}\p{Hiragana}\p{Katakana}\u{30fc}\u{ff70}\u{ff9e}\u{ff9f}]")
            .expect("a fixed pattern")
    });
    let text = text.filter(|text| !text.is_empty())?;
    if !CJK.is_match(text) {
        return None;
    }
    let letter = |c: char| c.is_alphabetic() || c.is_numeric();
    let cjk = |c: char| CJK.is_match(c.encode_utf8(&mut [0; 4]));
    let mut out = String::with_capacity(text.len());
    let mut previous: Option<char> = None;
    for c in text.chars() {
        if previous.is_some_and(|p| (cjk(p) && letter(c)) || (letter(p) && cjk(c))) {
            out.push('\u{200b}');
        }
        out.push(c);
        previous = Some(c);
    }
    Some(out)
}

fn sql(e: rusqlite::Error) -> BackupError {
    BackupError::Refused(e.to_string())
}

fn parse(text: &str) -> R<Value> {
    crate::json_input::from_str(text).map_err(|e| BackupError::Refused(e.to_string()))
}

fn rewrite_messages(db: &Connection, paths: &RestorePaths, moved: bool) -> R<()> {
    let has_search = db
        .prepare("PRAGMA table_info(messages)")
        .map_err(sql)?
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(sql)?
        .any(|name| name.is_ok_and(|n| n == "search_text"));
    if moved {
        let mut select = db
            .prepare("SELECT rowid, thread_id, id, json FROM messages WHERE rowid > ? ORDER BY rowid LIMIT 500")
            .map_err(sql)?;
        let mut update = db
            .prepare(&format!(
                "UPDATE messages SET json = ?, text = ?{} WHERE thread_id = ? AND id = ?",
                if has_search { ", search_text = ?" } else { "" }
            ))
            .map_err(sql)?;
        let mut after = 0_i64;
        loop {
            let rows: Vec<(i64, Sql, Sql, String)> = select
                .query_map([after], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })
                .map_err(sql)?
                .collect::<Result<_, _>>()
                .map_err(sql)?;
            let Some(last) = rows.last() else { break };
            after = last.0;
            for (_, thread, id, json) in rows {
                let mut message = parse(&json)?;
                paths.message(&mut message)?;
                let next = js_json::stringify(&message).map_err(BackupError::Refused)?;
                if next == json {
                    continue;
                }
                let text = message.get("text").and_then(text_of);
                let mut params: Vec<Sql> = vec![
                    Sql::Text(next),
                    text.map_or(Sql::Null, |t| Sql::Text(t.to_owned())),
                ];
                if has_search {
                    params.push(cjk_search_text(text).map_or(Sql::Null, Sql::Text));
                }
                params.extend([thread, id]);
                update
                    .execute(rusqlite::params_from_iter(params))
                    .map_err(sql)?;
            }
        }
    }
    // Import is not a restart: the source may still be running, so never execute a copy of its pending work.
    let followups = db
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'chat_followups'",
            [],
            |_| Ok(()),
        )
        .is_ok();
    if followups {
        let rows: Vec<(Sql, String)> = db
            .prepare("SELECT id, payload FROM chat_followups WHERE status IN ('pending', 'dispatching', 'interrupted')")
            .map_err(sql)?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(sql)?
            .collect::<Result<_, _>>()
            .map_err(sql)?;
        for (id, payload) in rows {
            let mut payload = parse(&payload)?;
            paths.message(&mut payload)?;
            if let Value::Object(map) = &mut payload {
                map.shift_remove("prompt");
            }
            let payload = js_json::stringify(&payload).map_err(BackupError::Refused)?;
            db.execute(
                "UPDATE chat_followups SET status = 'interrupted', payload = ? WHERE id = ?",
                rusqlite::params![payload, id],
            )
            .map_err(sql)?;
        }
    }
    Ok(())
}

fn settle_assignments(db: &Connection) -> R<()> {
    let now = now_ms();
    let rows: Vec<(Sql, String)> = db
        .prepare("SELECT id, json FROM assignments WHERE status NOT IN ('completed', 'failed', 'cancelled')")
        .map_err(sql)?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(sql)?
        .collect::<Result<_, _>>()
        .map_err(sql)?;
    for (id, json) in rows {
        let mut assignment = parse(&json)?;
        let Value::Object(map) = &mut assignment else {
            continue;
        };
        put(map, "status", json!("failed"));
        put(map, "outcome", json!("interrupted"));
        put(
            map,
            "outcomeDetail",
            json!("Not resumed after workspace restore."),
        );
        put(map, "result", json!("Not resumed after workspace restore."));
        put(map, "finishedAt", json!(now));
        put(map, "lastActivityAt", json!(now));
        for key in ["restart", "question", "answer"] {
            map.shift_remove(key);
        }
        let text = js_json::stringify(&assignment).map_err(BackupError::Refused)?;
        db.execute(
            "UPDATE assignments SET status = 'failed', finished_at = ?, json = ? WHERE id = ?",
            rusqlite::params![now as i64, text, id],
        )
        .map_err(sql)?;
        db.execute(
            "INSERT INTO assignment_events (assignment_id, at, kind, detail) VALUES (?, ?, 'settled', ?)",
            rusqlite::params![
                id,
                now as i64,
                "failed: interrupted — Not resumed after workspace restore."
            ],
        )
        .map_err(sql)?;
    }
    Ok(())
}

fn in_transaction(path: &Path, work: impl FnOnce(&Connection) -> R<()>) -> R<()> {
    let db = Connection::open(path).map_err(sql)?;
    db.execute_batch("BEGIN").map_err(sql)?;
    work(&db)?;
    db.execute_batch("COMMIT").map_err(sql)?;
    db.query_row("PRAGMA journal_mode = DELETE", [], |_| Ok(()))
        .map_err(sql)
}

fn each_record<'a>(
    list: &'a mut Value,
    key: &str,
) -> impl Iterator<Item = &'a mut Map<String, Value>> {
    list.get_mut(key)
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object_mut)
}

/// `restoredWorkspaceConfig`: the backup's portable sections over the destination's own configuration.
fn restored_config(portable: &Value, destination: &Value) -> R<Value> {
    let Some(destination) = destination.as_object() else {
        return refuse(
            "Invalid destination workspace configuration; connections were not changed.",
        );
    };
    const PORTABLE: [&str; 9] = [
        "profile",
        "language",
        "budgets",
        "billing",
        "rooms",
        "threads",
        "localVm",
        "features",
        "browserProfiles",
    ];
    let mut restored: Map<String, Value> = destination
        .iter()
        .filter(|(key, _)| !PORTABLE.contains(&key.as_str()) && key.as_str() != "threadTitles")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let carried = super::export::portable_config(portable)?;
    for (key, value) in carried.as_object().into_iter().flatten() {
        put(&mut restored, key, value.clone());
    }
    if let Some(model) = destination.get("threadTitles").and_then(|t| t.get("model")) {
        let mut titles = restored
            .get("threadTitles")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        put(&mut titles, "model", model.clone());
        put(&mut restored, "threadTitles", Value::Object(titles));
    }
    let own = destination.get("features").and_then(Value::as_object);
    let mut features = restored
        .get("features")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    features.shift_remove("sharedComputers");
    if let Some(shared) = own.and_then(|own| own.get("sharedComputers")) {
        put(&mut features, "sharedComputers", shared.clone());
    }
    if features.is_empty() {
        restored.shift_remove("features");
    } else {
        put(&mut restored, "features", Value::Object(features));
    }
    Ok(Value::Object(restored))
}

fn rand_hex() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("the system's random source");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn ephemeral_token(path: &str) -> bool {
    path == "hook-tokens" || path.starts_with("hook-tokens/") || path == "sessions.json.open"
}

fn link_state(path: &str) -> bool {
    LINK_STATE_FILES.contains(
        &path
            .split('/')
            .next()
            .unwrap_or_default()
            .to_lowercase()
            .as_str(),
    )
}

fn prepare(data_dir: &Path, id: &str, manifest: &Manifest, step: &dyn Fn(&str)) -> R<PathBuf> {
    let data_dir = resolve(data_dir)?;
    local_auth_outside_snapshot(&data_dir)?;
    let job = job_path(&data_dir, id)?;
    let prepared = job.join("apply").join("data");
    if exists(&job.join("apply")) {
        fs::remove_dir_all(job.join("apply"))?;
    }
    let destination = data_dir.to_string_lossy().into_owned();
    let paths = RestorePaths::new(&manifest.source_data_dir, &destination)?;
    let moved = manifest.source_data_dir != destination;
    step("prepare-begin");
    folder(&prepared)?;
    let installed: Vec<_> = manifest
        .entries
        .iter()
        .filter(|e| {
            !ephemeral_token(&e.path)
                && !legacy_mailbox(&e.path)
                && !thread_rows_file(&e.path)
                && !link_state(&e.path)
        })
        .collect();
    for entry in installed.iter().filter(|e| e.directory) {
        folder(&prepared.join(&entry.path))?;
    }
    for entry in installed.iter().filter(|e| !e.directory) {
        let copied = copy_regular(
            &job.join("staged").join("data").join(&entry.path),
            &prepared.join(&entry.path),
        )?;
        if copied.sha256 != entry.sha256 {
            return refuse("A workspace backup file failed its checksum.");
        }
    }
    step("prepare-copied");
    fold_legacy_sidecars(&prepared)?;
    let roster = |name: &str, change: &dyn Fn(&mut Value) -> R<()>| {
        change_json(&prepared, name, |value| {
            if value
                .as_array()
                .is_some_and(|items| items.iter().any(|i| i.get("threadsIn").is_some()))
            {
                return refuse(
                    "This backup keeps threads in thread rows; this server restores only backups that carry them inline.",
                );
            }
            change(value)
        })
    };
    roster("bots.json", &|value| {
        let Some(bots) = value.as_array_mut() else {
            return refuse("Invalid bot definitions in workspace backup.");
        };
        for bot in bots.iter_mut().filter(|b| b.is_object()) {
            paths.fields(bot);
            let map = bot.as_object_mut().expect("a record");
            if let Some(Value::String(soul)) = map.get_mut("soul") {
                *soul = paths.text(soul);
            }
            map.shift_remove("voice");
        }
        Ok(())
    })?;
    roster("groups.json", &|value| {
        paths.fields(value);
        for group in value
            .as_array_mut()
            .into_iter()
            .flatten()
            .filter_map(Value::as_object_mut)
        {
            if let Some(Value::String(bulletin)) = group.get_mut("bulletin") {
                *bulletin = paths.text(bulletin);
            }
        }
        Ok(())
    })?;
    for name in [
        "config.json",
        "routines.json",
        "routines-events.json",
        "calendar-calls.json",
    ] {
        change_json(&prepared, name, |value| {
            paths.fields(value);
            Ok(())
        })?;
    }
    for entry in installed
        .iter()
        .filter(|e| !e.directory && e.size <= MAX_METADATA && INSTRUCTION_FILE.is_match(&e.path))
    {
        let file = prepared.join(&entry.path);
        let before = String::from_utf8_lossy(&fs::read(&file)?).into_owned();
        let after = paths.text(&before);
        if after != before {
            write_atomic(&file, after.as_bytes(), entry.mode)?;
        }
    }
    step("prepare-paths");
    let (old_config, new_config) = (data_dir.join("config.json"), prepared.join("config.json"));
    if exists(&old_config) || exists(&new_config) {
        let portable = if exists(&new_config) {
            private_json(&new_config)?
        } else {
            json!({})
        };
        let destination = if exists(&old_config) {
            private_json(&old_config)?
        } else {
            json!({})
        };
        write_json(&new_config, &restored_config(&portable, &destination)?)?;
    }
    let mut homes = vec!["vm-home".to_owned()];
    let vm_homes = data_dir.join("vm-homes");
    if entry_exists(&vm_homes)? {
        if !fs::symlink_metadata(&vm_homes)?.is_dir() {
            return refuse(
                "Stop managed desktops and repair the VM home directory before restoring.",
            );
        }
        let mut names: Vec<String> = fs::read_dir(&vm_homes)?
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .collect();
        names.sort();
        homes.extend(
            names
                .into_iter()
                .filter(|n| {
                    valid_relative(n)
                        && !crate::bot_move_files::excluded_auth(&format!("vm-homes/{n}"))
                })
                .map(|n| format!("vm-homes/{n}")),
        );
    }
    for home in homes {
        let at = data_dir.join(&home);
        if !entry_exists(&at)? {
            continue;
        }
        if !fs::symlink_metadata(&at)?.is_dir() {
            return refuse(
                "Stop managed desktops and repair the VM home directory before restoring.",
            );
        }
        let source = at.join(".browser-profiles");
        if !entry_exists(&source)? {
            continue;
        }
        folder(&prepared.join(&home))?;
        copy_tree(&source, &prepared.join(&home).join(".browser-profiles"))?;
    }
    for name in ["routines.json", "routines-events.json"] {
        change_json(&prepared, name, |value| {
            if !value.is_object() {
                return refuse("Invalid routine definitions in workspace backup.");
            }
            for routine in each_record(value, "routines") {
                put(routine, "enabled", json!(false));
                let before = routine
                    .get("updatedAt")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                put(
                    routine,
                    "updatedAt",
                    json!((now_ms() as f64).max(before + 1.0)),
                );
                if let Some(Value::String(prompt)) = routine.get_mut("prompt") {
                    *prompt = paths.text(prompt);
                }
            }
            for run in each_record(value, "runs") {
                if matches!(
                    run.get("status").and_then(text_of),
                    Some("queued" | "running" | "waiting")
                ) {
                    put(run, "status", json!("failed"));
                    put(
                        run,
                        "error",
                        json!("This queued or active run was not resumed after workspace restore."),
                    );
                    put(run, "finishedAt", json!(now_ms()));
                    if run.get("target").and_then(text_of) == Some("room-goal") {
                        put(run, "goalStatus", json!("failed"));
                    }
                }
            }
            Ok(())
        })?;
    }
    for name in ["webhooks.json", "webhooks-events.json"] {
        change_json(&prepared, name, |value| {
            if !value.is_object() {
                return refuse("Invalid webhook definitions in workspace backup.");
            }
            let old = data_dir.join(name);
            let destination = if exists(&old) {
                private_json(&old)?
            } else {
                json!({})
            };
            let old_hooks: Vec<Value> = destination
                .get("webhooks")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for hook in each_record(value, "webhooks") {
                put(hook, "enabled", json!(false));
                put(hook, "verificationPending", json!(false));
                let previous = old_hooks.iter().find(|old| {
                    old.is_object()
                        && old.get("id") == hook.get("id")
                        && old.get("endpointId") == hook.get("endpointId")
                });
                let kept = previous
                    .and_then(|p| p.get("secretHash"))
                    .and_then(text_of)
                    .filter(|h| SECRET_HASH.is_match(h));
                put(
                    hook,
                    "secretHash",
                    json!(kept.map_or_else(rand_hex, str::to_owned)),
                );
                if kept.is_some()
                    && let Some(sealed) = previous
                        .and_then(|p| p.get("sealedSecret"))
                        .and_then(text_of)
                        .filter(|s| !s.is_empty())
                {
                    put(hook, "sealedSecret", json!(sealed));
                }
            }
            Ok(())
        })?;
    }
    change_json(&prepared, "calendar-calls.json", |value| {
        if !value.is_object() {
            return refuse("Invalid calendar definitions in workspace backup.");
        }
        for call in each_record(value, "calls") {
            put(call, "nextRunAt", Value::Null);
        }
        Ok(())
    })?;
    for name in ["app-triggers.json", "app-triggers-events.json"] {
        change_json(&prepared, name, |value| {
            if !value.is_object() {
                return refuse("Invalid app automations in workspace backup.");
            }
            for trigger in each_record(value, "triggers") {
                put(trigger, "enabled", json!(false));
            }
            Ok(())
        })?;
    }
    if exists(&prepared.join("delegations.json")) {
        write_json(&prepared.join("delegations.json"), &json!({}))?;
    }
    if exists(&prepared.join("browser-cleanups.json")) {
        write_json(&prepared.join("browser-cleanups.json"), &json!([]))?;
    }
    for entry in manifest
        .entries
        .iter()
        .filter(|e| MESSAGES_JSON.is_match(&e.path))
    {
        change_json(&prepared, &entry.path, |value| {
            if let Value::Array(items) = value {
                items.iter_mut().try_for_each(|m| paths.message(m))
            } else {
                value
                    .get_mut("messages")
                    .and_then(Value::as_array_mut)
                    .into_iter()
                    .flatten()
                    .try_for_each(|m| paths.message(m))
            }
        })?;
    }
    step("prepare-json");
    let messages = prepared.join("messages.db");
    if exists(&messages) {
        in_transaction(&messages, |db| rewrite_messages(db, &paths, moved))?;
    }
    let runtime = prepared.join("runtime.db");
    if exists(&runtime) {
        in_transaction(&runtime, settle_assignments)?;
    }
    step("prepare-databases");
    Ok(prepared)
}

/// `preserved`: a name the restore never moves, whose own copy of the workspace's identity and credentials stays.
fn preserved(name: &str) -> bool {
    let folded = name.to_lowercase();
    excluded(&folded)
        && !LIVE_SIDECARS.contains(&folded.as_str())
        && !WAITS.contains(&folded.as_str())
        && !thread_rows_file(&folded)
}

fn kept_in_place(name: &str) -> bool {
    preserved(name) || name.to_lowercase() == "sessions.json.open"
}

struct Journal {
    id: String,
    phase: String,
    existing: Vec<String>,
    incoming: Vec<String>,
}

impl Journal {
    fn to_value(&self, phase: &str) -> Value {
        json!({"id": self.id, "phase": phase, "existing": self.existing, "incoming": self.incoming})
    }

    fn read(path: &Path) -> R<Self> {
        Self::parse(&private_json(path)?)
    }

    fn parse(raw: &Value) -> R<Self> {
        let bad = || {
            BackupError::Refused(
                "Invalid restore recovery journal. Original data was preserved; recovery needs attention."
                    .into(),
            )
        };
        let id = raw
            .get("id")
            .and_then(text_of)
            .filter(|id| is_v4(id))
            .ok_or_else(bad)?
            .to_owned();
        let phase = raw
            .get("phase")
            .and_then(text_of)
            .filter(|p| ["applying", "committed", "rolled-back"].contains(p))
            .ok_or_else(bad)?
            .to_owned();
        let names = |key: &str| -> R<Vec<String>> {
            let invalid = || BackupError::Refused("Invalid restore recovery paths.".into());
            let list = raw.get(key).and_then(Value::as_array).ok_or_else(invalid)?;
            let names: Vec<String> = list
                .iter()
                .map(|n| {
                    n.as_str().map(str::to_owned).filter(|n| {
                        valid_relative(n)
                            && !n.contains('/')
                            && (!preserved(n) || legacy_mailbox(n) || link_state(n))
                    })
                })
                .collect::<Option<_>>()
                .ok_or_else(invalid)?;
            if names.iter().collect::<std::collections::HashSet<_>>().len() != names.len() {
                return Err(invalid());
            }
            Ok(names)
        };
        Ok(Self {
            id,
            phase,
            existing: names("existing")?,
            incoming: names("incoming")?,
        })
    }
}

fn rename(from: &Path, to: &Path) -> R<()> {
    Ok(fs::rename(from, to)?)
}

fn rollback(data_dir: &Path, journal: &Journal) -> R<()> {
    let stage = job_path(data_dir, &journal.id)?.join("apply").join("data");
    let saved = backup_root(data_dir)?
        .join(format!("safety-{}", journal.id))
        .join("data");
    for name in &journal.incoming {
        let (live, staged) = (data_dir.join(name), stage.join(name));
        let original_moved = !journal.existing.contains(name) || entry_exists(&saved.join(name))?;
        if original_moved && !entry_exists(&staged)? && entry_exists(&live)? {
            rename(&live, &staged)?;
        }
    }
    for name in &journal.existing {
        let original = saved.join(name);
        if !entry_exists(&original)? {
            continue;
        }
        let live = data_dir.join(name);
        if entry_exists(&live)? {
            return refuse(
                "Restore rollback found conflicting files. Both copies are preserved for recovery.",
            );
        }
        rename(&original, &live)?;
    }
    let root = backup_root(data_dir)?;
    let previous = root
        .join(format!("safety-{}", journal.id))
        .join("previous-restore.json");
    let last = root.join("last-restore.json");
    if exists(&previous) {
        write_json(&last, &private_json(&previous)?)?;
    } else if exists(&last)
        && private_json(&last)?.get("id").and_then(text_of) == Some(journal.id.as_str())
    {
        fs::remove_file(&last)?;
    }
    Ok(())
}

fn read_staged(data_dir: &Path, id: &str) -> R<(Manifest, Value, Value)> {
    let directory = job_path(data_dir, id)?;
    let ready = private_json(&directory.join("ready.json"))?;
    if ready.get("id").and_then(text_of) != Some(id) {
        return refuse("This workspace backup is not ready to restore.");
    }
    let manifest = validate_manifest(&private_json(
        &directory.join("staged").join("manifest.json"),
    )?)?;
    let (summary, state) = (manifest.summary.clone(), manifest.client_state.clone());
    Ok((manifest, summary, state))
}

/// What a restore of staged backup `id` would bring, as `readStagedWorkspaceBackup`.
pub fn read_staged_metadata(data_dir: &Path, id: &str) -> R<Value> {
    let (_, summary, state) = read_staged(data_dir, id)?;
    Ok(json!({"id": id, "summary": summary, "clientState": state}))
}

/// `commitPendingWorkspaceRestore`: everything is prepared (and so judged) now, and only then is the request written.
pub fn commit_pending(data_dir: &Path, id: &str) -> R<Value> {
    let root = backup_root(data_dir)?;
    if exists(&root.join("pending-restore.json")) {
        return refuse("A workspace restore is already waiting for restart.");
    }
    if exists(&root.join(format!("safety-{id}"))) {
        return refuse(
            "This restore was already attempted. Preview the backup again to create a fresh restore attempt.",
        );
    }
    let (_, summary, _) = read_staged(data_dir, id)?;
    let manifest = validate_staged(&job_path(data_dir, id)?.join("staged"), None)?;
    prepare(data_dir, id, &manifest, &|_| {})?;
    write_json(&root.join("pending-restore.json"), &json!({ "id": id }))?;
    Ok(json!({"id": id, "restartRequired": true, "summary": summary}))
}

/// `readPendingWorkspaceRestoreMetadata`.
pub fn read_pending_metadata(data_dir: &Path) -> R<Option<Value>> {
    let path = backup_root(data_dir)?.join("pending-restore.json");
    if !exists(&path) {
        return Ok(None);
    }
    let pending = private_json(&path)?;
    let Some(id) = pending.get("id").and_then(text_of) else {
        return refuse("Invalid pending workspace restore.");
    };
    read_staged_metadata(data_dir, id).map(Some)
}

/// `readLastWorkspaceRestore`.
pub fn read_last(data_dir: &Path) -> R<Option<Value>> {
    let path = backup_root(data_dir)?.join("last-restore.json");
    if !exists(&path) {
        return Ok(None);
    }
    let raw = private_json(&path)?;
    if raw.get("restored") != Some(&json!(true))
        || !raw.get("id").and_then(text_of).is_some_and(is_v4)
    {
        return refuse("Invalid workspace restore receipt.");
    }
    Ok(Some(raw))
}

fn finish(data_dir: &Path, id: &str, consume_pending: bool) -> R<Value> {
    let root = backup_root(data_dir)?;
    let (manifest, summary, mut state) = read_staged(data_dir, id)?;
    if let Some(Value::String(drafts)) = state.get("omb-draft-attachments").cloned() {
        let rewritten = (|| {
            let mut value: Value = crate::json_input::from_str(&drafts).ok()?;
            RestorePaths::new(
                &manifest.source_data_dir,
                &resolve(data_dir).ok()?.to_string_lossy(),
            )
            .ok()?
            .fields(&mut value);
            js_json::stringify(&value).ok()
        })();
        if let Some(text) = rewritten {
            put(
                state.as_object_mut().expect("a record"),
                "omb-draft-attachments",
                json!(text),
            );
        }
    }
    let left = job_path(data_dir, id)?.join("left-behind.json");
    let mut result = Map::new();
    put(&mut result, "restored", json!(true));
    put(&mut result, "id", json!(id));
    put(
        &mut result,
        "safetyCopyPath",
        json!(root.join(format!("safety-{id}")).to_string_lossy()),
    );
    put(&mut result, "summary", summary);
    put(&mut result, "clientState", state);
    put(&mut result, "pathsRewritten", json!(true));
    if exists(&left) {
        put(&mut result, "leftBehind", private_json(&left)?);
    }
    let result = Value::Object(result);
    write_json(&root.join("last-restore.json"), &result)?;
    if consume_pending {
        remove_if_present(&root.join("pending-restore.json"))?;
    }
    Ok(result)
}

fn remove_if_present(path: &Path) -> R<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// `applyPendingWorkspaceRestore`: call it after the data-directory lease, before anything reads the workspace.
pub fn apply_pending(data_dir: &Path, options: &ApplyOptions) -> R<Value> {
    let step = options.step;
    let root = backup_root(data_dir)?;
    let (journal_file, pending_file) = (
        root.join("restore-journal.json"),
        root.join("pending-restore.json"),
    );
    if exists(&journal_file) {
        let previous = Journal::read(&journal_file)?;
        if previous.phase == "applying" {
            rollback(data_dir, &previous)?;
            step("rollback-done");
            write_json(&journal_file, &previous.to_value("rolled-back"))?;
            remove_if_present(&pending_file)?;
            return Ok(
                json!({"restored": false, "rolledBack": true, "id": previous.id,
                "safetyCopyPath": root.join(format!("safety-{}", previous.id)).to_string_lossy()}),
            );
        }
        if previous.phase == "committed" && exists(&pending_file) {
            let pending = private_json(&pending_file)?;
            if pending.get("id").and_then(text_of) == Some(previous.id.as_str()) {
                return finish(data_dir, &previous.id, true);
            }
        }
    }
    let Some(pending) = read_pending_metadata(data_dir)? else {
        return Ok(json!({"restored": false}));
    };
    let id = pending["id"].as_str().expect("an id").to_owned();
    let safety = root.join(format!("safety-{id}"));
    if entry_exists(&safety)? {
        let saved = safety.join("data");
        let meta = fs::symlink_metadata(&safety)?;
        if !meta.is_dir()
            || (entry_exists(&saved)?
                && (!fs::symlink_metadata(&saved)?.is_dir()
                    || fs::read_dir(&saved)?.next().is_some()))
        {
            return refuse(
                "A safety copy already exists for this restore. Original files have not been changed.",
            );
        }
        remove_if_present(&pending_file)?;
        return Ok(
            json!({"restored": false, "rolledBack": true, "id": id, "safetyCopyPath": safety.to_string_lossy()}),
        );
    }
    let staged = job_path(data_dir, &id)?.join("staged");
    let manifest = if options.checked {
        validate_manifest(&private_json(&staged.join("manifest.json"))?)?
    } else {
        validate_staged(&staged, None)?
    };
    (options.on_checked)();
    let prepared = prepare(data_dir, &id, &manifest, step)?;
    step("prepared");
    folder(&safety.join("data"))?;
    step("safety-folder");
    let data_dir = resolve(data_dir)?;
    let names = |dir: &Path, keep: &dyn Fn(&str) -> bool| -> R<Vec<String>> {
        let mut names: Vec<String> = fs::read_dir(dir)?
            .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect::<Result<_, _>>()?;
        names.retain(|n| keep(n));
        names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        Ok(names)
    };
    let journal = Journal {
        id: id.clone(),
        phase: "applying".into(),
        existing: names(&data_dir, &|n| !kept_in_place(n))?,
        incoming: names(&prepared, &|_| true)?,
    };
    for name in journal.existing.iter().chain(&journal.incoming) {
        if !valid_relative(name) || name.contains('/') || preserved(name) {
            return refuse("Unsafe workspace restore target.");
        }
    }
    write_json(
        &safety.join("manifest.json"),
        &json!({"id": id, "createdAt": iso_now(), "originalEntries": journal.existing}),
    )?;
    step("safety-manifest");
    let last = root.join("last-restore.json");
    if exists(&last) {
        write_json(&safety.join("previous-restore.json"), &private_json(&last)?)?;
    }
    step("previous-receipt");
    write_json(&journal_file, &journal.to_value("applying"))?;
    step("journal");
    let moved = (|| -> R<()> {
        for (i, name) in journal.existing.iter().enumerate() {
            rename(&data_dir.join(name), &safety.join("data").join(name))?;
            step(&format!("moved-out-{i}"));
        }
        for (i, name) in journal.incoming.iter().enumerate() {
            if entry_exists(&prepared.join(name))? {
                rename(&prepared.join(name), &data_dir.join(name))?;
            }
            step(&format!("moved-in-{i}"));
        }
        finish(&data_dir, &id, false)?;
        step("receipt");
        write_json(&journal_file, &journal.to_value("committed"))
    })();
    if moved.is_err() {
        rollback(&data_dir, &journal)?;
        write_json(&journal_file, &journal.to_value("rolled-back"))?;
        remove_if_present(&pending_file)?;
        return refuse(ROLLED_BACK_TEXT);
    }
    step("committed");
    finish(&data_dir, &id, true)
}

fn iso_now() -> String {
    jiff::Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%S.%3fZ")
        .to_string()
}

/// `removeWorkspaceBackupJob`.
pub fn remove_job(data_dir: &Path, id: &str) -> R<()> {
    let path = job_path(data_dir, id)?;
    let root = backup_root(data_dir)?;
    for name in [
        "pending-restore.json",
        "restore-journal.json",
        "last-restore.json",
    ] {
        if exists(&root.join(name))
            && private_json(&root.join(name))?.get("id").and_then(text_of) == Some(id)
        {
            return refuse(
                "This backup is still needed for restore or recovery and cannot be removed.",
            );
        }
    }
    if exists(&root.join(format!("safety-{id}"))) {
        return refuse("This backup has a recovery copy and cannot be removed.");
    }
    let prefix = format!("{SET_ASIDE_PREFIX}{id}-");
    if fs::read_dir(&root)?
        .any(|e| e.is_ok_and(|e| e.file_name().to_string_lossy().starts_with(&prefix)))
    {
        return refuse(
            "This backup's restore was set aside; it is kept so it can be restored again.",
        );
    }
    if !entry_exists(&path)? {
        return Ok(());
    }
    let meta = fs::symlink_metadata(&path)?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return refuse("Unsafe workspace backup cleanup target.");
    }
    Ok(fs::remove_dir_all(&path)?)
}

fn read_lenient(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn write_lenient(path: &Path, value: &Value) -> R<()> {
    let text = serde_json::to_string(value).map_err(|e| BackupError::Refused(e.to_string()))?;
    Ok(write_atomic(path, text.as_bytes(), 0o600)?)
}

fn sha256_file(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    Some(format!("{:x}", Sha256::digest(fs::read(path).ok()?)))
}

/// Whether `journal` is one a restore may be recovered from: the check `start_pending` makes of the file on disk.
pub fn check_journal(journal: &Value) -> bool {
    Journal::parse(journal).is_ok()
}

/// `startPendingWorkspaceRestore`: a start that did not finish a restore is counted, and one that cannot is set aside.
pub fn start_pending(data_dir: &Path, options: &ApplyOptions, log: &dyn Fn(&str)) -> R<Value> {
    let root = backup_root(data_dir)?;
    let pending_file = root.join("pending-restore.json");
    let journal_file = root.join("restore-journal.json");
    let attempts_file = root.join("restore-attempts.json");
    let notice = |receipt: Value| {
        let mut receipt = receipt.as_object().cloned().unwrap_or_default();
        receipt.insert("at".into(), json!(iso_now()));
        if write_lenient(
            &root.join("restore-set-aside.json"),
            &Value::Object(receipt),
        )
        .is_err()
        {
            log("workspace restore: could not save the note that a restore was not installed");
        }
    };
    let forget = || {
        let _ = fs::remove_file(&attempts_file);
    };
    let requested = read_lenient(&pending_file);
    let id = requested
        .as_ref()
        .and_then(|r| r.get("id"))
        .and_then(text_of)
        .map(str::to_owned);
    let valid_id = id.as_deref().filter(|id| is_v4(id));
    let copy_began = || {
        if exists(&journal_file) {
            let journal = read_lenient(&journal_file);
            if journal.as_ref().is_none_or(|j| {
                !j.is_object()
                    || j["phase"] == "applying"
                    || (id.is_some() && j["id"].as_str() == id.as_deref())
            }) {
                return true;
            }
        }
        valid_id.is_some_and(|id| exists(&root.join(format!("safety-{id}"))))
    };
    let rolled_back = |result: Value, starts: u64| {
        if result["rolledBack"] == json!(true) {
            notice(
                json!({"id": result["id"], "reason": "failed", "starts": starts, "error": ROLLED_BACK_TEXT}),
            );
        }
        result
    };
    let stuck = || {
        if exists(&journal_file) {
            let journal = read_lenient(&journal_file);
            let Some(j) = journal.filter(|j| {
                j.is_object()
                    && ["applying", "committed", "rolled-back"]
                        .contains(&j["phase"].as_str().unwrap_or_default())
            }) else {
                return true;
            };
            if j["phase"] == "applying"
                || (j["phase"] == "committed"
                    && j["id"].as_str() == id.as_deref()
                    && exists(&pending_file))
            {
                return true;
            }
        }
        exists(&pending_file)
            && valid_id.is_some_and(|id| {
                fs::read_dir(root.join(format!("safety-{id}")).join("data"))
                    .is_ok_and(|mut d| d.next().is_some())
            })
    };
    let threw_after_copy = |error: BackupError, starts: u64| -> BackupError {
        if stuck() {
            notice(
                json!({"id": id, "reason": "attention", "starts": starts, "error": error.to_string()}),
            );
            log(&format!(
                "workspace restore: restore {} needs attention: its copy began and its recovery stops every start ({error}). The original files are kept in .backups; nothing was deleted",
                id.as_deref().unwrap_or("(unreadable)")
            ));
        } else if !exists(&pending_file) {
            notice(
                json!({"id": id, "reason": "failed", "starts": starts, "error": ROLLED_BACK_TEXT}),
            );
        }
        error
    };
    if !exists(&pending_file) || copy_began() {
        forget();
        return apply_pending(data_dir, options)
            .map(|r| rolled_back(r, 0))
            .map_err(|e| threw_after_copy(e, 0));
    }
    let job = valid_id.map(|id| root.join(id));
    let before = read_lenient(&attempts_file)
        .filter(|s| s["id"].as_str() == id.as_deref() && s["starts"].is_u64());
    let starts = before
        .as_ref()
        .and_then(|b| b["starts"].as_u64())
        .unwrap_or(0)
        + 1;
    let set_aside = |reason: &str, error: Option<String>| -> Value {
        let kept = format!(
            "{SET_ASIDE_PREFIX}{}-{}.json",
            valid_id.unwrap_or("unreadable"),
            now_ms()
        );
        if fs::rename(&pending_file, root.join(&kept)).is_err() {
            log(&format!(
                "workspace restore: restore {} could not be set aside; the workspace opens as it was and the next start tries again",
                id.as_deref().unwrap_or("(unreadable)")
            ));
            return json!({"restored": false});
        }
        forget();
        if let Some(job) = job.as_ref().filter(|j| j.is_dir()) {
            let _ = fs::remove_dir_all(job.join("apply"));
        }
        let counted = if reason == "unfinished" {
            starts - 1
        } else {
            starts
        };
        let mut receipt = json!({"id": id, "reason": reason, "starts": counted, "keptAs": kept});
        if let Some(error) = &error {
            receipt["error"] = json!(error);
        }
        notice(receipt);
        log(&format!(
            "workspace restore: restore {} was set aside and not installed ({}); the workspace opened as it was. Its request is kept as .backups/{kept}",
            id.as_deref().unwrap_or("(unreadable)"),
            error.unwrap_or_else(|| format!("{counted} starts did not finish it"))
        ));
        json!({"restored": false})
    };
    if before
        .as_ref()
        .is_some_and(|b| b["starts"].as_u64().unwrap_or(0) >= RESTORE_START_LIMIT)
    {
        return Ok(set_aside("unfinished", None));
    }
    let manifest_hash = || {
        job.as_ref()
            .and_then(|j| sha256_file(&j.join("staged").join("manifest.json")))
    };
    let hash = before
        .as_ref()
        .filter(|b| b["checked"] == json!(true))
        .and_then(|_| manifest_hash());
    let checked =
        hash.is_some() && before.as_ref().and_then(|b| b["manifest"].as_str()) == hash.as_deref();
    let mut attempt =
        json!({"id": id, "starts": starts, "limit": RESTORE_START_LIMIT, "startedAt": iso_now()});
    if checked {
        attempt["checked"] = json!(true);
        attempt["manifest"] = json!(hash);
    }
    if let Err(error) = write_lenient(&attempts_file, &attempt) {
        return Ok(set_aside("failed", Some(error.to_string())));
    }
    log(&format!(
        "workspace restore: installing restore {}, start {starts} of at most {RESTORE_START_LIMIT}{}",
        id.as_deref().unwrap_or("(unreadable)"),
        if checked {
            " (its files were checked by an earlier start)"
        } else {
            ""
        }
    ));
    let on_checked = || {
        (options.on_checked)();
        if let Some(manifest) = manifest_hash() {
            let mut marked = attempt.clone();
            marked["checked"] = json!(true);
            marked["manifest"] = json!(manifest);
            let _ = write_lenient(&attempts_file, &marked);
        }
    };
    let inner = ApplyOptions {
        checked,
        on_checked: &on_checked,
        step: options.step,
    };
    match apply_pending(data_dir, &inner) {
        Err(error) => {
            if !copy_began() {
                return Ok(set_aside("failed", Some(error.to_string())));
            }
            forget();
            Err(threw_after_copy(error, starts))
        }
        Ok(result) => {
            forget();
            Ok(rolled_back(result, starts))
        }
    }
}
