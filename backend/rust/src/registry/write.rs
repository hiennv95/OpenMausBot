use crate::{thread_link::ThreadLink, workspace_lease::WorkspaceLease};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
use std::time::SystemTime;
use tempfile::NamedTempFile;
use uuid::Uuid;

mod bots;
mod departments;
mod inline;
pub(crate) use bots::recover_inline_append;
pub use bots::{
    ApprovalSuggestion, BotDraft, CreatedBot, DraftPicture, FilePackage, ModelChoice, RequiredApp,
    RoomDraft, RoomResponder, RoomTaskSave, TeamBatch, add_personal_bots, add_team,
    adopt_room_audience_floor, adopt_room_turn_timeout, apply_bot_thread_selection,
    bots_without_model, chiefs_in_charge_of, create_personal_bot, create_room, create_room_task,
    forget_bot_thread_context_in, give_bots_a_model, note_bot_thread_activity,
    note_bot_thread_asked, note_bot_thread_usage, note_bot_thread_usage_in,
    note_room_thread_activity, patch_bot_profile, pin_bot_turn_folder, read_bot_turn_records,
    recover_pending_bot_append, save_bot_resume_cursor, select_bot_thread, select_room_task,
    set_bot_main_thread,
};
pub use bots::{confirm_bot_turn_cursor, note_bot_turn_dispatched};
pub use bots::{
    delete_bot, delete_room, leave_room, leave_rooms, patch_bot_fields, patch_room,
    patch_room_task, pick_bot_thread_model, prune_bot_from_group, reorder_rooms, set_fields,
};
pub use departments::{department_names, register_department};

const GENERATION: &str = "registry.generation";
const MAX_GENERATION: u64 = (1 << 53) - 1;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Generation {
    database: String,
    generation: u64,
    sum: String,
}

impl Generation {
    fn new(database: String, generation: u64) -> Self {
        let digest = Sha256::digest(format!("{database}\n{generation}\n\n"));
        Self {
            database,
            generation,
            sum: format!(
                "{:016x}",
                u64::from_be_bytes(digest[..8].try_into().unwrap())
            ),
        }
    }

    fn stage(&self, directory: &Path) -> io::Result<NamedTempFile> {
        let mut file = NamedTempFile::new_in(directory)?;
        let line = serde_json::to_string(self)?;
        writeln!(file, "{line:191}")?;
        file.as_file().sync_all()?;
        Ok(file)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedTask {
    pub thread_id: String,
    pub title: String,
    pub created_at: u64,
    updated_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    creation_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    resume_cursors: serde_json::Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<Value>,
    #[serde(flatten)]
    pub approval: TaskApproval,
    unread: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quiet: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    opened_by: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    routine_run_id: Option<String>,
}

/// What a person's request adds to a new task beyond its title and approval.
#[derive(Default)]
pub struct TaskOptions {
    pub cwd: Option<String>,
    pub project_id: Option<String>,
    pub model_selection: Option<Value>,
    pub quiet: bool,
    pub device: Option<String>,
    /// Who opened the thread when it is not the person: the bot of another place that handed work over.
    pub opened_by: Option<Value>,
    /// The id the thread takes, when the caller needs it before the task exists.
    pub thread_id: Option<String>,
    /// The automation run this thread is the working place of.
    pub routine_run_id: Option<String>,
}

impl CreatedTask {
    fn new(
        title: &str,
        creation_key: Option<String>,
        approval: TaskApproval,
        options: TaskOptions,
    ) -> io::Result<Self> {
        let title = thread_title(title, "New thread")?;
        let created_at = timestamp()?;
        Ok(Self {
            thread_id: options
                .thread_id
                .unwrap_or_else(|| Uuid::new_v4().to_string()),
            title,
            created_at,
            updated_at: created_at,
            creation_key,
            cwd: options.cwd,
            project_id: options.project_id,
            resume_cursors: serde_json::Map::new(),
            model_selection: options.model_selection,
            approval,
            unread: false,
            quiet: options.quiet.then_some(true),
            opened_by: options.opened_by,
            routine_run_id: options.routine_run_id,
        })
    }

    pub fn creation_key(&self) -> Option<&str> {
        self.creation_key.as_deref()
    }
}

pub enum TaskSave {
    Created(Box<CreatedTask>),
    Existing(String),
}

pub struct DesktopSendId(String);

impl DesktopSendId {
    pub fn parse(raw: String) -> Option<Self> {
        ((16..=80).contains(&raw.len())
            && raw
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
        .then_some(Self(raw))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[cfg(test)]
    fn creation_key(&self, bot: &str) -> String {
        self.scoped_creation_key(bot, None)
    }

    fn scoped_creation_key(&self, owner: &str, device: Option<&str>) -> String {
        let scope = json!([owner, ["loopback", null, device], self.0]);
        URL_SAFE_NO_PAD.encode(Sha256::digest(scope.to_string().as_bytes()))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskApproval {
    pub approval_mode: String,
    #[serde(default)]
    pub auto_approve: bool,
    #[serde(default)]
    pub always_allow: Vec<String>,
}

impl TaskApproval {
    pub fn ask() -> Self {
        Self {
            approval_mode: "ask".into(),
            auto_approve: false,
            always_allow: Vec::new(),
        }
    }
}

/// Get or create an Ask task without changing the bot's selection.
pub fn create_unselected_ask_task(
    lease: &mut WorkspaceLease,
    bot: &str,
    title: &str,
    send_id: Option<DesktopSendId>,
) -> io::Result<TaskSave> {
    create_desktop_task(lease, bot, title, send_id, None, TaskApproval::ask())
}

pub fn create_desktop_task(
    lease: &mut WorkspaceLease,
    bot: &str,
    title: &str,
    send_id: Option<DesktopSendId>,
    select_with_main: Option<&str>,
    approval: TaskApproval,
) -> io::Result<TaskSave> {
    create_desktop_task_with(
        lease,
        bot,
        title,
        send_id,
        select_with_main,
        approval,
        TaskOptions::default(),
        |_| Ok(()),
    )
}

/// `admit` runs after a retry of the same send ID is ruled out and before anything is written; it may complete the options, and its error is returned as is.
#[allow(clippy::too_many_arguments)]
pub fn create_desktop_task_with(
    lease: &mut WorkspaceLease,
    bot: &str,
    title: &str,
    send_id: Option<DesktopSendId>,
    select_with_main: Option<&str>,
    approval: TaskApproval,
    options: TaskOptions,
    admit: impl FnOnce(&mut TaskOptions) -> io::Result<()>,
) -> io::Result<TaskSave> {
    create_desktop_task_checkpoint(
        lease,
        bot,
        title,
        send_id,
        select_with_main,
        approval,
        (options, admit),
        |_| {},
    )
}

#[allow(clippy::too_many_arguments)]
fn create_desktop_task_checkpoint(
    lease: &mut WorkspaceLease,
    bot: &str,
    title: &str,
    send_id: Option<DesktopSendId>,
    select_with_main: Option<&str>,
    approval: TaskApproval,
    (mut options, admit): (TaskOptions, impl FnOnce(&mut TaskOptions) -> io::Result<()>),
    checkpoint: impl Fn(bots::Phase),
) -> io::Result<TaskSave> {
    lease.ensure_current()?;
    let directory = lease.directory();
    let creation_key = send_id.map(|id| id.scoped_creation_key(bot, options.device.as_deref()));
    if inline::is_inline(directory)? {
        return inline::create_task(
            lease,
            bot,
            title,
            creation_key,
            select_with_main,
            approval,
            (options, admit),
        );
    }
    let mut db = open_settled_registry(directory)?;
    sql(db.pragma_update(None, "synchronous", "FULL"))?;
    sql(db.pragma_update(None, "fullfsync", true))?;
    let transaction = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let (database, generation) = checked_generation(directory, &transaction)?;

    let bots = checked_roster(directory, &transaction, "bots.json", "bot", generation)?;
    checked_roster(directory, &transaction, "groups.json", "group", generation)?;
    let Some(index) = bots.iter().position(|record| record["id"] == bot) else {
        return Err(io::Error::new(io::ErrorKind::NotFound, "bot not found"));
    };

    if let Some(key) = &creation_key
        && let Some(thread_id) = existing_task(&transaction, "bot", bot, key)?
    {
        return Ok(TaskSave::Existing(thread_id));
    }

    admit(&mut options)?;
    let task = CreatedTask::new(title, creation_key, approval, options)?;
    prepend_task(&transaction, "bot", bot, &task.thread_id, &task)?;
    if let Some(main) = select_with_main {
        let mut replacement = bots[index].clone();
        let fields = replacement.as_object_mut().expect("validated bot roster");
        apply_bot_thread_selection(fields, &Value::Null, &task.thread_id, main);
        let staged = bots::stage_selected_task(
            directory,
            &transaction,
            (database, generation),
            index,
            replacement,
            &task.thread_id,
        )?;
        sql(transaction.commit())?;
        staged.finish(directory, &mut db, checkpoint)?;
        return Ok(TaskSave::Created(Box::new(task)));
    }
    let next = generation + 1;
    set_generation(&transaction, next)?;
    let staged = Generation::new(database, next).stage(directory)?;
    sql(transaction.commit())?;

    let evidence = staged
        .persist(directory.join(GENERATION))
        .map_err(|error| error.error)
        .and_then(|_| File::open(directory)?.sync_all());
    if let Err(error) = evidence {
        // Upstream compensates a permission-bearing row save if its generation evidence cannot be synced.
        return match compensate(&mut db, &task.thread_id, next + 1) {
            Ok(()) => Err(error),
            Err(undo) => Err(io::Error::other(format!(
                "task {} commit could not be confirmed ({error}); compensation failed ({undo})",
                task.thread_id
            ))),
        };
    }
    Ok(TaskSave::Created(Box::new(task)))
}

/// Registers a built task record (a fork) at the front of a bot's list and selects nothing.
pub fn prepend_forked_task(
    lease: &mut WorkspaceLease,
    bot: &str,
    record: &Value,
) -> io::Result<()> {
    place_task(lease, bot, record, true)
}

/// Registers a conversation a send carried at the end of a bot's list, as Node's `patchBot({ tasks })` does, and selects nothing.
pub fn append_carried_task(
    lease: &mut WorkspaceLease,
    bot: &str,
    record: &Value,
) -> io::Result<()> {
    place_task(lease, bot, record, false)
}

fn place_task(
    lease: &mut WorkspaceLease,
    bot: &str,
    record: &Value,
    front: bool,
) -> io::Result<()> {
    lease.ensure_current()?;
    if inline::is_inline(lease.directory())? {
        return inline::place_task_record(lease, bot, record, front);
    }
    place_task_row(lease, "bot", bot, record, front)
}

/// A task row of a format-3 folder at one end of its owner's list; the owner's own record is left as it is.
fn place_task_row(
    lease: &mut WorkspaceLease,
    kind: &str,
    owner: &str,
    record: &Value,
    front: bool,
) -> io::Result<()> {
    let directory = lease.directory();
    let id = record["threadId"]
        .as_str()
        .ok_or_else(|| invalid("a task needs a thread ID"))?
        .to_owned();
    let mut db = open_settled_registry(directory)?;
    sql(db.pragma_update(None, "synchronous", "FULL"))?;
    sql(db.pragma_update(None, "fullfsync", true))?;
    let transaction = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let (database, generation) = checked_generation(directory, &transaction)?;
    let bots = checked_roster(directory, &transaction, "bots.json", "bot", generation)?;
    let groups = checked_roster(directory, &transaction, "groups.json", "group", generation)?;
    let owners = if kind == "bot" { &bots } else { &groups };
    if !owners.iter().any(|candidate| candidate["id"] == owner) {
        return Err(io::Error::new(io::ErrorKind::NotFound, "owner not found"));
    }
    place_row(&transaction, kind, owner, &id, record, front)?;
    let next = generation + 1;
    set_generation(&transaction, next)?;
    let staged = Generation::new(database, next).stage(directory)?;
    sql(transaction.commit())?;
    let evidence = staged
        .persist(directory.join(GENERATION))
        .map_err(|error| error.error)
        .and_then(|_| File::open(directory)?.sync_all());
    if let Err(error) = evidence {
        return match compensate(&mut db, &id, next + 1) {
            Ok(()) => Err(error),
            Err(undo) => Err(io::Error::other(format!(
                "task {id} commit could not be confirmed ({error}); compensation failed ({undo})"
            ))),
        };
    }
    Ok(())
}

/// Registers a conversation a send carried at the end of a room's list.
pub fn append_carried_room_task(
    lease: &mut WorkspaceLease,
    room: &str,
    record: &Value,
) -> io::Result<()> {
    lease.ensure_current()?;
    if inline::is_inline(lease.directory())? {
        return bots::append_room_task_inline(lease, room, record);
    }
    place_task_row(lease, "group", room, record, false)
}

/// Registers a built task record (a room fork) at the front of a room's list and selects nothing.
pub fn prepend_forked_room_task(
    lease: &mut WorkspaceLease,
    room: &str,
    record: &Value,
) -> io::Result<()> {
    lease.ensure_current()?;
    if inline::is_inline(lease.directory())? {
        return bots::prepend_room_task_inline(lease, room, record);
    }
    place_task_row(lease, "group", room, record, true)
}

fn existing_task(
    db: &Connection,
    kind: &str,
    owner: &str,
    key: &str,
) -> io::Result<Option<String>> {
    sql(db
        .query_row(
            "SELECT thread_id FROM threads WHERE owner_kind = ?1 AND owner_id = ?2
         AND creation_key = ?3 AND deleted_at IS NULL ORDER BY seq LIMIT 1",
            (kind, owner, key),
            |row| row.get(0),
        )
        .optional())
}

fn prepend_task(
    db: &Connection,
    kind: &str,
    owner: &str,
    id: &str,
    task: &impl Serialize,
) -> io::Result<()> {
    place_row(db, kind, owner, id, task, true)
}

fn place_row(
    db: &Connection,
    kind: &str,
    owner: &str,
    id: &str,
    task: &impl Serialize,
    front: bool,
) -> io::Result<()> {
    let (first, last): (i64, Option<i64>) = sql(db.query_row(
        "SELECT COALESCE(MIN(seq), 1), MAX(seq) FROM threads WHERE owner_kind = ?1 AND owner_id = ?2 AND deleted_at IS NULL",
        (kind, owner), |row| Ok((row.get(0)?, row.get(1)?)),
    ))?;
    let (step, from) = if front {
        (-1, first)
    } else {
        (1, last.unwrap_or(-1))
    };
    let sequence = from
        .checked_add(step)
        .filter(|seq| seq.unsigned_abs() <= MAX_GENERATION)
        .ok_or_else(|| invalid("thread list sequence exhausted"))?;
    sql(db.execute(
        "INSERT INTO threads(thread_id, owner_kind, owner_id, seq, record) VALUES (?1, ?2, ?3, ?4, ?5)",
        (id, kind, owner, sequence, serde_json::to_string(task)?),
    ))?;
    Ok(())
}

fn thread_title(title: &str, fallback: &str) -> io::Result<String> {
    let title =
        title.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'));
    let mut prefix: Vec<_> = title.encode_utf16().take(80).collect();
    if prefix.is_empty() {
        prefix.extend(fallback.encode_utf16());
    }
    String::from_utf16(&prefix).map_err(io::Error::other)
}

pub struct BotThreadMetadata {
    title: Option<String>,
    pinned: Option<bool>,
    archive: Option<ThreadArchive>,
    message_pin: Option<MessagePin>,
    snooze: Option<ThreadSnooze>,
    link: Option<ThreadLinkChange>,
}

pub enum ThreadArchive {
    Archived(ThreadTimestamp),
    Restore,
}

pub enum MessagePin {
    Set(String),
    Clear,
}

pub enum ThreadSnooze {
    Set(ThreadTimestamp),
    Clear,
}

pub enum ThreadLinkChange {
    Set(ThreadLink),
    Clear,
}

pub struct ThreadTimestamp(serde_json::Number);

impl ThreadTimestamp {
    pub fn new(number: serde_json::Number) -> Option<Self> {
        let at = number.as_f64()?;
        if !at.is_finite() || at < 0.0 {
            return None;
        }
        Some(Self(if at == 0.0 { 0.into() } else { number }))
    }
}

impl BotThreadMetadata {
    pub fn new(title: Option<&str>, pinned: Option<bool>) -> io::Result<Self> {
        Ok(Self {
            title: title
                .map(|title| thread_title(title, "New thread"))
                .transpose()?,
            pinned,
            archive: None,
            message_pin: None,
            snooze: None,
            link: None,
        })
    }

    pub fn with_archive(mut self, archive: ThreadArchive) -> Self {
        self.archive = Some(archive);
        self
    }

    pub fn with_message_pin(mut self, pin: MessagePin) -> Self {
        self.message_pin = Some(pin);
        self
    }

    pub fn with_snooze(mut self, snooze: ThreadSnooze) -> Self {
        self.snooze = Some(snooze);
        self
    }

    pub fn with_link(mut self, link: ThreadLinkChange) -> Self {
        self.link = Some(link);
        self
    }

    pub fn apply(&self, row: &mut serde_json::Map<String, Value>) {
        if let Some(title) = &self.title {
            row.insert("title".into(), json!(title));
            row.insert("titleMode".into(), json!("manual"));
        }
        match self.pinned {
            Some(true) => {
                row.insert("pinned".into(), Value::Bool(true));
            }
            Some(false) => {
                row.shift_remove("pinned");
            }
            None => {}
        }
        match &self.message_pin {
            Some(MessagePin::Set(id)) => {
                row.insert("pinnedMessageId".into(), json!(id));
            }
            Some(MessagePin::Clear) => {
                row.shift_remove("pinnedMessageId");
            }
            None => {}
        }
        match &self.link {
            Some(ThreadLinkChange::Set(link)) => link.set(row),
            Some(ThreadLinkChange::Clear) => {
                row.shift_remove("link");
                row.insert("linkAuto".into(), Value::Bool(false));
            }
            None => {}
        }
        match &self.snooze {
            Some(ThreadSnooze::Set(at)) => {
                row.insert("snoozedUntil".into(), Value::Number(at.0.clone()));
            }
            Some(ThreadSnooze::Clear) => {
                row.shift_remove("snoozedUntil");
            }
            None => {}
        }
        match &self.archive {
            Some(ThreadArchive::Archived(at)) => {
                row.insert("archivedAt".into(), Value::Number(at.0.clone()));
            }
            Some(ThreadArchive::Restore) => {
                row.shift_remove("archivedAt");
            }
            None => {}
        }
    }

    pub fn save(
        &self,
        lease: &WorkspaceLease,
        bot: &str,
        thread: &str,
        new_main: Option<&str>,
    ) -> io::Result<Option<Value>> {
        if inline::is_inline(lease.directory())? {
            return inline::edit_metadata(lease, bot, thread, self, new_main);
        }
        if let Some(main) = new_main {
            return bots::save_metadata_and_main(lease, bot, thread, self, main, |_| {});
        }
        edit_bot_thread(lease, bot, thread, |row| {
            self.apply(row);
            (true, row.get("title").cloned())
        })
    }
}

#[derive(Clone, Copy)]
pub enum BotReadChange<'a> {
    Read(Option<&'a str>),
    TurnStarted,
    ActivityEnded,
    Hold(&'a str),
    ReleaseHold,
    ReplyFinished,
}

impl BotReadChange<'_> {
    pub fn apply(self, record: &mut serde_json::Map<String, Value>) -> bool {
        let wake = matches!(
            self,
            Self::Hold(_) | Self::TurnStarted | Self::ReplyFinished | Self::ActivityEnded
        );
        let mut changed = wake
            && record.get("snoozedUntil").and_then(Value::as_f64) == Some(0.0)
            && record.shift_remove("snoozedUntil").is_some();
        let (unread, hold, cursor) = match self {
            Self::Read(cursor) => (Some(false), None, cursor),
            Self::TurnStarted => (Some(false), None, None),
            Self::ActivityEnded => return changed,
            Self::Hold(id) => (Some(true), Some(id), None),
            Self::ReleaseHold => (None, None, None),
            Self::ReplyFinished => (Some(true), None, None),
        };
        if let Some(unread) = unread
            && (record.get("unread") == Some(&Value::Bool(true))) != unread
        {
            record.insert("unread".into(), json!(unread));
            changed = true;
        }
        match hold {
            Some(id) if record.get("heldUnread").and_then(Value::as_str) != Some(id) => {
                record.insert("heldUnread".into(), json!(id));
                changed = true;
            }
            None => changed |= record.shift_remove("heldUnread").is_some(),
            _ => (),
        }
        if let Some(id) = cursor
            && record.get("lastReadMessageId").and_then(Value::as_str) != Some(id)
        {
            record.insert("lastReadMessageId".into(), json!(id));
            changed = true;
        }
        changed
    }
}

/// Save the read state in the authoritative thread row.
pub fn change_bot_thread_read(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    change: BotReadChange<'_>,
) -> io::Result<bool> {
    edit_bot_thread(lease, bot, thread, |row| {
        let changed = change.apply(row);
        (changed, changed)
    })
}

/// Node's `patchTask` for the settings a move carries: the keys a conversation lacks, in the order Node's task fields keep.
pub fn adopt_task_settings(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    project: Option<&str>,
    model: Option<&Value>,
    approval: Option<&str>,
    snooze: Option<&Value>,
) -> io::Result<()> {
    edit_bot_thread(lease, bot, thread, |row| {
        if let Some(project) = project {
            row.insert("projectId".into(), json!(project));
        }
        if let Some(model) = model {
            row.insert("modelSelection".into(), model.clone());
        }
        if let Some(mode) = approval {
            row.insert("approvalMode".into(), json!(mode));
            row.insert("autoApprove".into(), json!(mode == "auto"));
        }
        if let Some(at) = snooze {
            row.insert("snoozedUntil".into(), at.clone());
        }
        if row
            .get("routineRunId")
            .is_some_and(|id| id != &Value::Null && id != "")
        {
            row.insert("unread".into(), Value::Bool(false));
        }
        (true, ())
    })
}

pub fn suggest_bot_thread_link(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    link: &ThreadLink,
) -> io::Result<bool> {
    edit_bot_thread(lease, bot, thread, |row| {
        let changed = link.suggest(row);
        (changed, changed)
    })
}

/// Sets (a value) or removes (null) fields of a bot's thread row, as the server's own bookkeeping does.
pub fn patch_bot_thread(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    fields: &serde_json::Map<String, Value>,
) -> io::Result<bool> {
    edit_bot_thread(lease, bot, thread, |row| {
        let mut changed = false;
        for (key, value) in fields {
            if value.is_null() {
                changed |= row.shift_remove(key).is_some();
            } else if row.get(key) != Some(value) {
                row.insert(key.clone(), value.clone());
                changed = true;
            }
        }
        (changed, changed)
    })
}

pub fn invalidate_bot_thread_resume(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
) -> io::Result<()> {
    edit_bot_thread(lease, bot, thread, |row| {
        let changed = row.get("rewound") != Some(&Value::Bool(true));
        if changed {
            row.insert("rewound".into(), Value::Bool(true));
        }
        (changed, ())
    })
}

fn edit_bot_thread<T>(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    edit: impl FnOnce(&mut serde_json::Map<String, Value>) -> (bool, T),
) -> io::Result<T> {
    let directory = lease.directory();
    if inline::is_inline(directory)? {
        return inline::edit_task(lease, bot, thread, edit);
    }
    let mut db = open_settled_registry(directory)?;
    sql(db.pragma_update(None, "synchronous", "FULL"))?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let (database, generation) = checked_generation(directory, &tx)?;
    let raw: String = sql(tx.query_row(
        "SELECT record FROM threads WHERE owner_kind = 'bot' AND owner_id = ?1
         AND thread_id = ?2 AND deleted_at IS NULL",
        (bot, thread),
        |row| row.get(0),
    ))?;
    let mut record: serde_json::Map<String, Value> = serde_json::from_str(&raw)?;
    let (changed, result) = edit(&mut record);
    if !changed {
        return Ok(result);
    }
    sql(tx.execute(
        "UPDATE threads SET record = ?3 WHERE owner_kind = 'bot' AND owner_id = ?1
         AND thread_id = ?2 AND deleted_at IS NULL",
        (bot, thread, serde_json::to_string(&record)?),
    ))?;
    let next = generation + 1;
    set_generation(&tx, next)?;
    let evidence = Generation::new(database, next).stage(directory)?;
    sql(tx.commit())?;
    if let Err(cause) = evidence.persist(directory.join(GENERATION)) {
        eprintln!(
            "thread edit saved with older generation evidence: {}",
            cause.error
        );
    }
    Ok(result)
}

/// Check that the owned workspace can safely load settled format-3 task rows.
pub fn validate_task_workspace(lease: &WorkspaceLease) -> io::Result<()> {
    let directory = lease.directory();
    let mut db = open_settled_registry_with(directory, super::open_owned_registry_read)?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Deferred))?;
    let (_, generation) = checked_generation(directory, &tx)?;
    checked_roster(directory, &tx, "bots.json", "bot", generation)?;
    checked_roster(directory, &tx, "groups.json", "group", generation)?;
    Ok(())
}

fn open_settled_registry(directory: &Path) -> io::Result<Connection> {
    open_settled_registry_with(directory, |path| {
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
    })
}

fn open_settled_registry_with(
    directory: &Path,
    open: impl FnOnce(&Path) -> rusqlite::Result<Connection>,
) -> io::Result<Connection> {
    let format = fs::read_to_string(directory.join("data-format.json"))?;
    if serde_json::from_str::<Value>(format.trim_start_matches('\u{feff}'))?["format"] != 3 {
        return Err(invalid("task writes require workspace format 3"));
    }
    match fs::symlink_metadata(directory.join("registry-stop.json")) {
        Ok(_) => return Err(invalid("workspace requires registry recovery")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    let db = sql(open(&directory.join("registry.db")))?;
    sql(db.busy_timeout(std::time::Duration::from_millis(250)))?;
    if sql(db.pragma_query_value(None, "journal_mode", |row| row.get::<_, String>(0)))? != "wal" {
        return Err(invalid("task writes require the registry's WAL layout"));
    }
    Ok(db)
}

fn checked_generation(directory: &Path, transaction: &Connection) -> io::Result<(String, u64)> {
    if meta(transaction, "undo")?.is_some() {
        return Err(invalid("workspace has pending registry recovery"));
    }
    let (database, generation) = registry_generation(directory, transaction)?;
    if generation >= MAX_GENERATION - 1 {
        return Err(invalid("registry generation exhausted"));
    }
    Ok((database, generation))
}

fn registry_generation(directory: &Path, transaction: &Connection) -> io::Result<(String, u64)> {
    if sql(transaction.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0)))? != 3
        || meta(transaction, "layout")?.as_deref() != Some("rows")
    {
        return Err(invalid(
            "task writes require settled format-3 registry rows",
        ));
    }
    let database = meta(transaction, "database_id")?
        .filter(|id| {
            !id.is_empty() && id.len() <= 100 && id.bytes().all(|byte| byte.is_ascii_graphic())
        })
        .ok_or_else(|| invalid("invalid registry database identity"))?;
    let generation: u64 = meta(transaction, "generation")?
        .and_then(|value| value.parse().ok())
        .filter(|value| (1..=MAX_GENERATION).contains(value))
        .ok_or_else(|| invalid("invalid registry generation"))?;
    let marker: Generation = serde_json::from_reader(File::open(directory.join(GENERATION))?)?;
    if marker.database != database
        || marker.generation > generation
        || Generation::new(database.clone(), marker.generation).sum != marker.sum
    {
        return Err(invalid(
            "registry generation evidence disagrees with SQLite",
        ));
    }

    Ok((database, generation))
}

fn checked_roster(
    directory: &Path,
    db: &Connection,
    name: &str,
    kind: &str,
    generation: u64,
) -> io::Result<Vec<Value>> {
    let records: Vec<Value> = match File::open(directory.join(name)) {
        Ok(file) => serde_json::from_reader(io::BufReader::new(file))?,
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && !sql(db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM threads WHERE owner_kind = ?1)",
                    [kind],
                    |row| row.get::<_, bool>(0),
                ))? =>
        {
            Vec::new()
        }
        Err(error) => return Err(error),
    };
    let mut owners = HashSet::new();
    let mut active_is_live = sql(db.prepare(
        "SELECT EXISTS(SELECT 1 FROM threads WHERE owner_kind = ?1 AND owner_id = ?2 AND thread_id = ?3 AND deleted_at IS NULL)",
    ))?;
    let mut tombstoned =
        sql(db.prepare("SELECT EXISTS(SELECT 1 FROM tombstones WHERE kind = ?1 AND id = ?2)"))?;
    for record in &records {
        let owner = record["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| invalid("roster contains an invalid owner ID"))?;
        if !owners.insert(owner)
            || sql(tombstoned.query_row((kind, owner), |row| row.get::<_, bool>(0)))?
        {
            return Err(invalid("roster contains a duplicate or retired owner"));
        }
        if kind == "group" && record["dm"] == true {
            continue;
        }
        let active = record["threadId"].as_str().unwrap_or("");
        if record.get("tasks").is_some()
            || record["threadsIn"]["generation"]
                .as_u64()
                .is_none_or(|mark| mark > generation)
            || !sql(active_is_live.query_row((kind, owner, active), |row| row.get::<_, bool>(0)))?
        {
            return Err(invalid(
                "roster has pending recovery or disagrees with SQLite rows",
            ));
        }
    }
    Ok(records)
}

fn meta(db: &Connection, key: &str) -> io::Result<Option<String>> {
    let cell: Option<String> = sql(db
        .query_row(
            "SELECT value FROM registry_meta WHERE key = ?1",
            [key],
            |row| row.get(0),
        )
        .optional())?;
    Ok(cell.map(|raw| serde_json::from_str::<String>(&raw).unwrap_or(raw)))
}

fn compensate(db: &mut Connection, id: &str, generation: u64) -> io::Result<()> {
    let undo = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    sql(undo.execute("DELETE FROM threads WHERE thread_id = ?1", [id]))?;
    set_generation(&undo, generation)?;
    sql(undo.commit())
}

fn set_generation(db: &Connection, generation: u64) -> io::Result<()> {
    let updated = sql(db.execute(
        "UPDATE registry_meta SET value = ?1 WHERE key = 'generation'",
        [generation.to_string()],
    ))?;
    if updated != 1 {
        return Err(invalid("registry generation update did not take effect"));
    }
    Ok(())
}

fn sql<T>(result: rusqlite::Result<T>) -> io::Result<T> {
    result.map_err(io::Error::other)
}

fn timestamp() -> io::Result<u64> {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis();
    u64::try_from(now).map_err(io::Error::other)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compensation_removes_only_the_failed_save_and_advances_generation() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE threads(thread_id TEXT PRIMARY KEY);
             INSERT INTO threads VALUES ('existing'), ('failed');
             CREATE TABLE registry_meta(key TEXT PRIMARY KEY, value TEXT);
             INSERT INTO registry_meta VALUES ('generation', '6');",
        )
        .unwrap();

        compensate(&mut db, "failed", 7).unwrap();

        let observed: (String, i32) = db
            .query_row(
                "SELECT group_concat(thread_id), COUNT(*) FROM threads",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(observed, ("existing".to_owned(), 1));
        assert_eq!(meta(&db, "generation").unwrap().as_deref(), Some("7"));
    }

    fn settled_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        fs::write(path.join("data-format.json"), "{\"format\":3}").unwrap();
        let db = Connection::open(path.join("registry.db")).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA user_version=3;
             CREATE TABLE registry_meta(key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE threads(thread_id TEXT PRIMARY KEY, owner_kind TEXT, owner_id TEXT, seq INTEGER, record TEXT, deleted_at TEXT, creation_key TEXT GENERATED ALWAYS AS (json_extract(record, '$.creationKey')) VIRTUAL);
             CREATE TABLE tombstones(kind TEXT, id TEXT);
             INSERT INTO registry_meta VALUES ('layout', '\"rows\"'), ('database_id', '\"db-1\"'), ('generation', '\"1\"');
             INSERT INTO threads(thread_id, owner_kind, owner_id, seq, record) VALUES ('thread-1', 'bot', 'bot-a', 1, '{}');",
        )
        .unwrap();
        drop(db);
        let marker = Generation::new("db-1".to_owned(), 1);
        fs::write(
            path.join(GENERATION),
            format!("{}\n", serde_json::to_string(&marker).unwrap()),
        )
        .unwrap();
        fs::write(
            path.join("bots.json"),
            "[{\"id\":\"bot-a\",\"threadId\":\"thread-1\",\"threadsIn\":{\"generation\":1}}]",
        )
        .unwrap();
        fs::write(path.join("groups.json"), "[]").unwrap();
        dir
    }

    #[test]
    fn ask_task_create_retry_and_guards() {
        let dir = settled_dir();
        let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
        validate_task_workspace(&lease).unwrap();

        let missing = create_unselected_ask_task(&mut lease, "ghost", "Hi", None);
        assert!(matches!(missing, Err(error) if error.kind() == io::ErrorKind::NotFound));

        let TaskSave::Created(task) = create_unselected_ask_task(
            &mut lease,
            "bot-a",
            "  Hello  ",
            DesktopSendId::parse("send-id_0123456789".to_owned()),
        )
        .unwrap() else {
            panic!("first send must create");
        };
        assert_eq!(task.title, "Hello");

        let TaskSave::Existing(existing) = create_unselected_ask_task(
            &mut lease,
            "bot-a",
            "Hello again",
            DesktopSendId::parse("send-id_0123456789".to_owned()),
        )
        .unwrap() else {
            panic!("retry must reuse");
        };
        assert_eq!(existing, task.thread_id);

        let TaskSave::Created(blank) =
            create_unselected_ask_task(&mut lease, "bot-a", "   ", None).unwrap()
        else {
            panic!("blank title must create");
        };
        assert_eq!(blank.title, "New thread");

        let split = format!("{}🧪", "a".repeat(79));
        assert!(create_unselected_ask_task(&mut lease, "bot-a", &split, None).is_err());
    }

    #[test]
    fn settled_workspace_guards_reject_bad_states() {
        let dir = settled_dir();
        let lease = WorkspaceLease::acquire(dir.path()).unwrap();

        fs::write(dir.path().join("data-format.json"), "{\"format\":2}").unwrap();
        assert!(validate_task_workspace(&lease).is_err());
        fs::write(dir.path().join("data-format.json"), "{\"format\":3}").unwrap();

        fs::write(dir.path().join("registry-stop.json"), "{}").unwrap();
        assert!(validate_task_workspace(&lease).is_err());
        fs::remove_file(dir.path().join("registry-stop.json")).unwrap();

        let db = Connection::open(dir.path().join("registry.db")).unwrap();
        db.execute("INSERT INTO registry_meta VALUES ('undo', '\"x\"')", [])
            .unwrap();
        drop(db);
        assert!(validate_task_workspace(&lease).is_err());
        let db = Connection::open(dir.path().join("registry.db")).unwrap();
        db.execute("DELETE FROM registry_meta WHERE key = 'undo'", [])
            .unwrap();
        db.execute("INSERT INTO tombstones VALUES ('bot', 'bot-a')", [])
            .unwrap();
        drop(db);
        assert!(validate_task_workspace(&lease).is_err());
    }

    #[test]
    fn roster_guards_reject_duplicates_and_mismatches() {
        let dir = settled_dir();
        let lease = WorkspaceLease::acquire(dir.path()).unwrap();

        fs::write(
            dir.path().join("bots.json"),
            "[{\"id\":\"bot-a\",\"threadId\":\"thread-1\",\"threadsIn\":{\"generation\":1}},{\"id\":\"bot-a\",\"threadId\":\"thread-1\",\"threadsIn\":{\"generation\":1}}]",
        )
        .unwrap();
        assert!(validate_task_workspace(&lease).is_err());

        fs::write(
            dir.path().join("bots.json"),
            "[{\"id\":\"bot-a\",\"threadId\":\"other\",\"threadsIn\":{\"generation\":1}}]",
        )
        .unwrap();
        assert!(validate_task_workspace(&lease).is_err());

        fs::write(
            dir.path().join("bots.json"),
            "[{\"id\":\"bot-a\",\"threadId\":\"thread-1\",\"threadsIn\":{\"generation\":99}}]",
        )
        .unwrap();
        assert!(validate_task_workspace(&lease).is_err());

        fs::write(
            dir.path().join("bots.json"),
            "[{\"id\":\"\",\"threadId\":\"thread-1\",\"threadsIn\":{\"generation\":1}}]",
        )
        .unwrap();
        assert!(validate_task_workspace(&lease).is_err());
    }

    #[test]
    fn desktop_send_id_bounds_match_the_wire_rule() {
        assert!(DesktopSendId::parse("a".repeat(15)).is_none());
        assert!(DesktopSendId::parse("a".repeat(16)).is_some());
        assert!(DesktopSendId::parse("a".repeat(80)).is_some());
        assert!(DesktopSendId::parse("a".repeat(81)).is_none());
        assert!(DesktopSendId::parse("send-id_0123456789".to_owned()).is_some());
        assert!(DesktopSendId::parse("send id 0123456789".to_owned()).is_none());
        assert!(DesktopSendId::parse("send.id.0123456789".to_owned()).is_none());
        assert!(DesktopSendId::parse(String::new()).is_none());

        let id = DesktopSendId::parse("send-id_0123456789".to_owned()).unwrap();
        assert_eq!(id.as_str(), "send-id_0123456789");
        assert_eq!(id.creation_key("bot-a"), id.creation_key("bot-a"));
        assert_ne!(id.creation_key("bot-a"), id.creation_key("bot-b"));
        let other = DesktopSendId::parse("send-id_0123456780".to_owned()).unwrap();
        assert_ne!(id.creation_key("bot-a"), other.creation_key("bot-a"));
    }

    #[test]
    fn created_task_exposes_its_creation_key() {
        let task = CreatedTask {
            thread_id: "thread".to_owned(),
            title: "Title".to_owned(),
            created_at: 1,
            updated_at: 1,
            creation_key: Some("key".to_owned()),
            cwd: None,
            project_id: None,
            resume_cursors: serde_json::Map::new(),
            model_selection: None,
            approval: TaskApproval::ask(),
            unread: false,
            quiet: None,
            opened_by: None,
            routine_run_id: None,
        };
        assert_eq!(task.creation_key(), Some("key"));
        let bare = CreatedTask {
            creation_key: None,
            ..task
        };
        assert_eq!(bare.creation_key(), None);
    }
}
