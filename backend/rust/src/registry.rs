//! Read roster records and conversation rows from a stopped workspace or a consistent backup.

#[cfg(unix)]
mod write;
#[cfg(unix)]
pub use write::{
    ApprovalSuggestion, BotDraft, BotReadChange, BotThreadMetadata, CreatedBot, DesktopSendId,
    DraftPicture, FilePackage, MessagePin, ModelChoice, RequiredApp, RoomDraft, RoomResponder,
    RoomTaskSave, TaskApproval, TaskOptions, TaskSave, TeamBatch, ThreadArchive, ThreadLinkChange,
    ThreadSnooze, ThreadTimestamp, add_personal_bots, add_team, adopt_room_audience_floor,
    adopt_room_turn_timeout, adopt_task_settings, append_carried_room_task, append_carried_task,
    apply_bot_thread_selection, bots_without_model, change_bot_thread_read, chiefs_in_charge_of,
    create_desktop_task, create_desktop_task_with, create_personal_bot, create_room,
    create_room_task, create_unselected_ask_task, department_names, forget_bot_thread_context_in,
    give_bots_a_model, invalidate_bot_thread_resume, note_bot_thread_activity,
    note_bot_thread_asked, note_bot_thread_usage, note_bot_thread_usage_in,
    note_room_thread_activity, patch_bot_profile, patch_bot_thread, pick_bot_thread_model,
    pin_bot_turn_folder, prepend_forked_room_task, prepend_forked_task, read_bot_turn_records,
    recover_pending_bot_append, register_department, save_bot_resume_cursor, select_bot_thread,
    select_room_task, set_bot_main_thread, set_fields, suggest_bot_thread_link,
    validate_task_workspace,
};
#[cfg(unix)]
pub use write::{confirm_bot_turn_cursor, note_bot_turn_dispatched};
#[cfg(unix)]
pub use write::{
    delete_bot, delete_room, leave_room, leave_rooms, patch_bot_fields, patch_room,
    patch_room_task, prune_bot_from_group, reorder_rooms,
};

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::Value;
use std::fs::File;
use std::io::{self, BufReader};
use std::path::Path;

#[derive(Clone, Copy)]
pub enum Part {
    Bots,
    Rooms,
}

impl Part {
    fn file(self) -> &'static str {
        match self {
            Self::Bots => "bots.json",
            Self::Rooms => "groups.json",
        }
    }

    fn owner(self) -> &'static str {
        match self {
            Self::Bots => "bot",
            Self::Rooms => "group",
        }
    }

    fn needs_rows(self, record: &Value) -> bool {
        record.is_object()
            && (record.get("threadsIn").is_some()
                || !(record["tasks"].is_array()
                    || matches!(self, Self::Rooms) && record["dm"] == true))
    }
}

#[derive(Debug)]
pub enum ReadError {
    File(io::Error),
    Json(serde_json::Error),
    Database(rusqlite::Error),
}

/// Read the named roster part, preserving unrecognized fields and materializing live tasks in storage order.
pub fn read_part(directory: &Path, part: Part) -> Result<Value, ReadError> {
    read_part_with(directory, part, |path| {
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
    })
}

/// Read an owned roster and let SQLite initialize missing WAL sidecars under the workspace lease.
#[cfg(unix)]
pub fn read_leased_part(
    lease: &crate::workspace_lease::WorkspaceLease,
    part: Part,
) -> Result<Value, ReadError> {
    read_part_with(lease.directory(), part, open_owned_registry_read)
}

#[cfg(unix)]
pub struct InlineWorkspaceRoster {
    pub bots: Vec<Value>,
    pub rooms: Vec<Value>,
}

/// Load the authoritative inline rosters of a leased, unflipped format-2 workspace.
/// SQLite may initialize missing WAL sidecars while checking the shadow database's layout.
#[cfg(unix)]
pub fn read_inline_workspace(
    lease: &crate::workspace_lease::WorkspaceLease,
) -> io::Result<InlineWorkspaceRoster> {
    let directory = lease.directory();
    let marker = std::fs::read_to_string(directory.join("data-format.json"))?;
    let marker: Value = serde_json::from_str(marker.trim_start_matches('\u{feff}'))?;
    if marker["format"] != 2 {
        return Err(invalid_layout("inline workspace requires format 2"));
    }
    match std::fs::symlink_metadata(directory.join("registry-stop.json")) {
        Ok(_) => return Err(invalid_layout("workspace requires registry recovery")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    write::recover_inline_append(directory)?;

    let database = directory.join("registry.db");
    if database.try_exists()? {
        let db = open_owned_registry_read(&database).map_err(io::Error::other)?;
        if is_flipped(&db).map_err(io::Error::other)? {
            return Err(invalid_layout(
                "workspace registry requires row-backed storage",
            ));
        }
    }

    Ok(InlineWorkspaceRoster {
        bots: read_inline_part(directory, Part::Bots)?,
        rooms: read_inline_part(directory, Part::Rooms)?,
    })
}

/// Whether a leased folder below data format 3 already holds settled row-backed threads, which pinned
/// Node 0674580e stamps format 3 at start (`server/data-format.ts` `dataFormatAtStart`).
#[cfg(unix)]
pub fn needs_format_3_marker(lease: &crate::workspace_lease::WorkspaceLease) -> io::Result<bool> {
    let directory = lease.directory();
    match std::fs::read_to_string(directory.join("data-format.json")) {
        Ok(text) => {
            let Ok(marker) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}'))
            else {
                return Ok(false);
            };
            if !matches!(marker["format"].as_u64(), Some(1 | 2)) {
                return Ok(false);
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let database = directory.join("registry.db");
    if !database.try_exists()? {
        return Ok(false);
    }
    Ok(settled_rows(&database).unwrap_or(false))
}

/// Whether a leased folder marked data format 3 holds its threads inline. A restored backup leaves it so: a backup carries
/// no `registry.db`, and the folder keeps its own marker. Pinned Node 7e949472 reads the layout from the records and keeps
/// the marker; Rust reads it from the marker.
#[cfg(unix)]
pub fn holds_threads_inline_at_format_3(
    lease: &crate::workspace_lease::WorkspaceLease,
) -> io::Result<bool> {
    let directory = lease.directory();
    let Ok(text) = std::fs::read_to_string(directory.join("data-format.json")) else {
        return Ok(false);
    };
    let marker = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}'));
    if !marker.is_ok_and(|marker| marker["format"] == 3) {
        return Ok(false);
    }
    let database = directory.join("registry.db");
    if database.try_exists()?
        && !open_owned_registry_read(&database)
            .and_then(|db| is_flipped(&db))
            .is_ok_and(|flipped| !flipped)
    {
        return Ok(false);
    }
    Ok(read_inline_part(directory, Part::Bots).is_ok()
        && read_inline_part(directory, Part::Rooms).is_ok())
}

#[cfg(unix)]
fn settled_rows(database: &Path) -> rusqlite::Result<bool> {
    let db = open_owned_registry_read(database)?;
    if db.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))? != 3 {
        return Ok(false);
    }
    let layout: Option<String> = db
        .query_row(
            "SELECT value FROM registry_meta WHERE key = 'layout'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let layout = layout.map(|raw| serde_json::from_str::<String>(&raw).unwrap_or(raw));
    Ok(layout.as_deref() == Some("rows"))
}

#[cfg(unix)]
fn read_inline_part(directory: &Path, part: Part) -> io::Result<Vec<Value>> {
    let file = match File::open(directory.join(part.file())) {
        Ok(file) => file,
        Err(error) if matches!(part, Part::Rooms) && error.kind() == io::ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        Err(error) => return Err(error),
    };
    let records: Vec<Value> = serde_json::from_reader(BufReader::new(file))?;
    if records
        .iter()
        .any(|record| !record.is_object() || part.needs_rows(record))
    {
        return Err(invalid_layout(
            "workspace roster does not hold all threads inline",
        ));
    }
    Ok(records)
}

#[cfg(unix)]
fn invalid_layout(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(unix)]
fn open_owned_registry_read(path: &Path) -> rusqlite::Result<Connection> {
    use rusqlite::config::DbConfig;

    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    db.pragma_update(None, "query_only", true)?;
    Ok(db)
}

fn read_part_with(
    directory: &Path,
    part: Part,
    open: impl FnOnce(&Path) -> rusqlite::Result<Connection>,
) -> Result<Value, ReadError> {
    let file = File::open(directory.join(part.file())).map_err(ReadError::File)?;
    let mut roster: Value =
        serde_json::from_reader(BufReader::new(file)).map_err(ReadError::Json)?;
    let Some(records) = roster
        .as_array_mut()
        .filter(|records| records.iter().any(|record| part.needs_rows(record)))
    else {
        return Ok(roster);
    };

    let marked = records
        .iter()
        .any(|record| record.get("threadsIn").is_some());
    let mut db = match open(&directory.join("registry.db")) {
        Ok(db) => db,
        Err(error) if marked => return Err(ReadError::Database(error)),
        Err(_) => return Ok(roster),
    };
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Deferred)
        .map_err(ReadError::Database)?;
    if !marked && !is_flipped(&tx).unwrap_or(false) {
        return Ok(roster);
    }

    let mut rows_for = tx
        .prepare(
            "SELECT record FROM threads
             WHERE owner_kind = ?1 AND owner_id = ?2 AND json_extract(record, '$.deletedAt') IS NULL
             ORDER BY seq",
        )
        .map_err(ReadError::Database)?;

    for record in records.iter_mut().filter(|record| part.needs_rows(record)) {
        let owner = record["id"].as_str().unwrap_or("");
        let mut rows = rows_for
            .query((part.owner(), owner))
            .map_err(ReadError::Database)?;
        let mut tasks = Vec::new();
        while let Some(row) = rows.next().map_err(ReadError::Database)? {
            let json: String = row.get(0).map_err(ReadError::Database)?;
            tasks.push(serde_json::from_str(&json).map_err(ReadError::Json)?);
        }
        let fields = record
            .as_object_mut()
            .expect("needs_rows requires an object");
        fields.remove("threadsIn");
        fields.insert("tasks".into(), Value::Array(tasks));
    }
    Ok(roster)
}

fn is_flipped(db: &Connection) -> rusqlite::Result<bool> {
    let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version >= 3 {
        return Ok(true);
    }
    let has_meta: bool = db.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'registry_meta')",
        [],
        |row| row.get(0),
    )?;
    if !has_meta {
        return Ok(false);
    }
    let layout = db
        .query_row(
            "SELECT value FROM registry_meta WHERE key = 'layout'",
            [],
            |row| {
                use rusqlite::types::ValueRef;
                match row.get_ref(0)? {
                    ValueRef::Text(bytes) => Ok(Some(String::from_utf8_lossy(bytes).into_owned())),
                    _ => Ok(None),
                }
            },
        )
        .optional()?
        .flatten();
    Ok(layout.is_some_and(|raw| serde_json::from_str::<String>(&raw).unwrap_or(raw) != "json"))
}
