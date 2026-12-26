use super::departments::Department;
use super::*;
use base64::engine::general_purpose::STANDARD;
use serde_json::value::RawValue;
use std::io::BufWriter;

mod create;
mod fields;
mod inline_batch;
#[path = "bot_lifecycle.rs"]
mod lifecycle;
mod node_undo;
mod profile;
pub use create::create_personal_bot;
pub use fields::{patch_bot_fields, pick_bot_thread_model, set_fields};
pub use inline_batch::chiefs_in_charge_of;
pub(crate) use inline_batch::recover as recover_inline_append;
pub use lifecycle::{
    delete_bot, delete_room, leave_room, leave_rooms, patch_room, prune_bot_from_group,
    reorder_rooms,
};
pub use profile::patch_bot_profile;

const FILE: &str = "bots.json";
const MAX_BATCH: usize = 200;
const MAX_ROSTER: u64 = 8 * 1024 * 1024;

pub struct BotDraft<'a> {
    pub name: &'a str,
    pub title: &'a str,
    pub description: &'a str,
    pub soul: &'a str,
    pub color: &'a str,
    pub mascot_expression: Option<&'a str>,
    pub mascot_body: Option<&'a str>,
    pub picture: Option<DraftPicture<'a>>,
    pub package: Option<FilePackage<'a>>,
}

/// A stored image a new bot shows, as `avatarUrl` and `avatarCrop`.
#[derive(Clone, Copy)]
pub struct DraftPicture<'a> {
    pub url: &'a str,
    pub crop: &'a str,
}

pub struct FilePackage<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub release: &'a str,
    pub required_apps: &'a [RequiredApp],
    pub agent_key: &'a str,
    pub suggested_approval: Option<ApprovalSuggestion>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalSuggestion {
    Ask,
    Auto,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RequiredApp {
    pub slug: String,
    pub label: String,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub optional: Option<bool>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelChoice<'a> {
    pub instance_id: &'a str,
    pub model: &'a str,
}

pub struct CreatedBot {
    pub id: Uuid,
    pub thread_id: Uuid,
    pub name: String,
    pub record: Value,
}

pub struct RoomDraft {
    pub name: String,
    pub member_indexes: Vec<usize>,
    pub bulletin: String,
    pub responder: RoomResponder,
}

#[derive(Clone, Copy)]
pub enum RoomResponder {
    Mentions,
    Everyone,
    Member(usize),
    Auto(Option<usize>),
}

pub struct TeamBatch<'a> {
    pub department: &'a str,
    pub brief: Option<&'a str>,
    pub bots: &'a [BotDraft<'a>],
    pub rooms: &'a [RoomDraft],
    pub leader: Option<usize>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Roster {
    Bots,
    Groups,
}

impl Roster {
    fn file(self) -> &'static str {
        match self {
            Self::Bots => FILE,
            Self::Groups => "groups.json",
        }
    }

    fn history(self) -> &'static str {
        match self {
            Self::Bots => "history.bots",
            Self::Groups => "history.groups",
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Undo {
    rust_bot_append: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rust_previous_hash: Option<String>,
    files: Vec<UndoFile>,
    rows: Vec<UndoRow>,
    tombstones: [(); 0],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rust_department: Option<Department>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UndoFile {
    file: Roster,
    pending_hash: String,
    previous_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rust_previous_hash: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct UndoRow {
    id: String,
    prev: Option<PreviousThread>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PreviousThread {
    kind: ThreadOwnerKind,
    owner: String,
    seq: i64,
    record: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum ThreadOwnerKind {
    Bot,
    Group,
}

impl ThreadOwnerKind {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Bot => "bot",
            Self::Group => "group",
        }
    }
}

#[derive(Deserialize, Serialize)]
struct HashEntry {
    hash: String,
    state: HashState,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum HashState {
    Pending,
    Accepted,
}

/// Append personal bots and Ask conversations after the caller prepares the result.
pub fn add_personal_bots<T>(
    lease: &mut WorkspaceLease,
    drafts: &[BotDraft<'_>],
    model: &ModelChoice<'_>,
    prepare: impl FnOnce(Vec<CreatedBot>) -> io::Result<T>,
) -> io::Result<T> {
    append(
        lease,
        drafts,
        model,
        None,
        |_, bots, _| prepare(bots),
        |_| {},
    )
}

pub fn add_team<T>(
    lease: &mut WorkspaceLease,
    team: TeamBatch<'_>,
    model: &ModelChoice<'_>,
    prepare: impl FnOnce(String, Vec<CreatedBot>, Vec<Value>) -> io::Result<T>,
) -> io::Result<T> {
    append(
        lease,
        team.bots,
        model,
        Some(&team),
        |section, bots, rooms| prepare(section.expect("department batch"), bots, rooms),
        |_| {},
    )
}

/// Settle an interrupted Rust bot append before starting an owned format-3 workspace.
pub fn recover_pending_bot_append(lease: &mut WorkspaceLease) -> io::Result<()> {
    let mut db = open_settled_registry(lease.directory())?;
    sql(db.pragma_update(None, "synchronous", "FULL"))?;
    sql(db.pragma_update(None, "fullfsync", true))?;
    recover_append(lease.directory(), &mut db)
}

/// Persist a bot's selected thread while keeping its main thread and stored task rows.
pub fn select_bot_thread(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    main: &str,
) -> io::Result<()> {
    select_thread(lease, bot, thread, main, |_| {})
}

fn select_thread(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    main: &str,
    checkpoint: impl Fn(Phase),
) -> io::Result<()> {
    lease.ensure_current()?;
    let directory = lease.directory();
    if super::inline::is_inline(directory)? {
        return super::inline::select_task(lease, bot, thread, main);
    }
    let mut db = open_settled_registry(directory)?;
    sql(db.pragma_update(None, "synchronous", "FULL"))?;
    sql(db.pragma_update(None, "fullfsync", true))?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let (database, generation) = checked_generation(directory, &tx)?;
    let bots = checked_roster(directory, &tx, FILE, "bot", generation)?;
    let Some(index) = bots.iter().position(|record| record["id"] == bot) else {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no such bot"));
    };
    let mut select = sql(tx.prepare(
        "SELECT record FROM threads WHERE owner_kind = 'bot' AND owner_id = ?1
         AND thread_id = ?2 AND deleted_at IS NULL",
    ))?;
    let task: Option<String> = sql(select.query_row((bot, thread), |row| row.get(0)).optional())?;
    let Some(task) = task else {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no such task"));
    };
    if !sql(select.exists((bot, main)))? {
        return Err(invalid("main thread must belong to the bot"));
    }
    drop(select);
    let task: Value = serde_json::from_str(&task)?;
    let mut replacement = bots[index].clone();
    let fields = replacement.as_object_mut().expect("validated bot roster");
    apply_bot_thread_selection(fields, &task, thread, main);
    if replacement == bots[index] {
        return Ok(());
    }
    let staged = stage_roster_change(
        directory,
        &tx,
        (database, generation),
        (Roster::Bots, index),
        replacement,
        vec![],
    )?;
    lease.ensure_current()?;
    sql(tx.commit())?;
    staged.finish(directory, &mut db, checkpoint)
}

pub fn read_bot_turn_records(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
) -> io::Result<(
    crate::engine::claude_invocation::BotRecord,
    crate::engine::claude_invocation::ThreadRecord,
)> {
    lease.ensure_current()?;
    let directory = lease.directory();
    if super::inline::is_inline(directory)? {
        let (bot_record, task) = super::inline::read_turn_records(directory, bot, thread)?;
        return Ok((
            serde_json::from_value(bot_record)?,
            serde_json::from_value(task)?,
        ));
    }
    let mut db = open_settled_registry_with(directory, crate::registry::open_owned_registry_read)?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Deferred))?;
    let generation = checked_generation(directory, &tx)?;
    let bots = checked_roster(directory, &tx, FILE, "bot", generation.1)?;
    let bot_record = bots
        .into_iter()
        .find(|record| record["id"] == bot)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such bot"))?;
    let task: String = sql(tx
        .query_row(
            "SELECT record FROM threads WHERE owner_kind = 'bot' AND owner_id = ?1
         AND thread_id = ?2 AND deleted_at IS NULL",
            (bot, thread),
            |row| row.get(0),
        )
        .optional())?
    .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such task"))?;
    let task: crate::engine::claude_invocation::ThreadRecord = serde_json::from_str(&task)?;
    if task.thread_id != thread {
        return Err(invalid(
            "task record identity does not match the registry row",
        ));
    }
    Ok((serde_json::from_value(bot_record)?, task))
}

pub fn save_bot_resume_cursor(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    instance: &str,
    session: &str,
) -> io::Result<()> {
    save_resume_cursor(lease, bot, thread, instance, Some(session), None, |_| {})
}

pub fn confirm_bot_turn_cursor(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    instance: &str,
    session: &str,
    rewound: bool,
) -> io::Result<()> {
    save_resume_cursor(
        lease,
        bot,
        thread,
        instance,
        Some(session),
        Some(rewound),
        |_| {},
    )
}

/// Node's `markTaskDispatched` for an engine that keeps no session: the conversation is now this instance's, so no
/// other engine resumes a session that lacks what was said here.
pub fn note_bot_turn_dispatched(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    instance: &str,
    rewound: bool,
) -> io::Result<()> {
    save_resume_cursor(lease, bot, thread, instance, None, Some(rewound), |_| {})
}

fn save_resume_cursor(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    instance: &str,
    session: Option<&str>,
    expected_rewind: Option<bool>,
    checkpoint: impl Fn(Phase),
) -> io::Result<()> {
    if instance.is_empty() || session.is_some_and(str::is_empty) {
        return Err(invalid("missing engine session identity"));
    }
    update_bot_turn_record(lease, bot, thread, checkpoint, |task, replacement| {
        let mirrored = replacement["threadId"] == thread;
        if expected_rewind.is_some_and(|expected| expected != (task["rewound"] == true)) {
            return Err(io::Error::other(
                "Claude rewind state changed before session confirmation",
            ));
        }
        let consumed_rewind = expected_rewind == Some(true);
        let external_context = task["lastInstanceId"]
            .as_str()
            .is_some_and(|id| id.starts_with("__openmaus_external_context__:"));
        if !consumed_rewind
            && (external_context || task["lastInstanceId"] == instance)
            && session.is_none_or(|session| {
                task["resumeCursors"][instance] == session
                    && (!mirrored || replacement["resumeCursors"][instance] == session)
            })
        {
            return Ok(false);
        }
        if !external_context {
            task["lastInstanceId"] = json!(instance);
        }
        let records = std::iter::once(task).chain(mirrored.then_some(replacement));
        for record in records {
            let fields = record
                .as_object_mut()
                .ok_or_else(|| invalid("invalid cursor owner"))?;
            if consumed_rewind {
                fields.insert("rewound".into(), json!(false));
                fields.insert("resumeCursors".into(), json!({}));
            }
            let cursors = fields.entry("resumeCursors").or_insert_with(|| json!({}));
            let cursors = cursors
                .as_object_mut()
                .ok_or_else(|| invalid("invalid resume cursors"))?;
            if let Some(session) = session {
                cursors.insert(instance.to_owned(), json!(session));
            }
        }
        Ok(true)
    })
}

pub fn pin_bot_turn_folder(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    private_folder: &str,
    keeps_private_folder: bool,
) -> io::Result<(Option<String>, bool)> {
    let mut selected = (None, false);
    update_bot_turn_record(
        lease,
        bot,
        thread,
        |_| {},
        |task, replacement| {
            let bot_record = serde_json::from_value(replacement.clone())?;
            let thread_record: crate::engine::claude_invocation::ThreadRecord =
                serde_json::from_value(task.clone())?;
            if thread_record.thread_id != thread {
                return Err(invalid(
                    "task record identity does not match the registry row",
                ));
            }
            let folder =
                thread_record.turn_folder(&bot_record, private_folder, keeps_private_folder)?;
            selected = (folder.cwd.map(str::to_owned), folder.reset_cursors);
            if !folder.pin {
                return Ok(false);
            }
            task["cwd"] = json!(folder.cwd);
            if folder.reset_cursors {
                task["resumeCursors"] = json!({});
                if replacement["threadId"] == thread {
                    replacement["resumeCursors"] = json!({});
                }
            }
            Ok(true)
        },
    )?;
    Ok(selected)
}

fn update_bot_turn_record(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    checkpoint: impl Fn(Phase),
    update: impl FnOnce(&mut Value, &mut Value) -> io::Result<bool>,
) -> io::Result<()> {
    lease.ensure_current()?;
    let directory = lease.directory();
    if super::inline::is_inline(directory)? {
        return super::inline::update_turn_record(lease, bot, thread, update);
    }
    let mut db = open_settled_registry(directory)?;
    sql(db.pragma_update(None, "synchronous", "FULL"))?;
    sql(db.pragma_update(None, "fullfsync", true))?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let generation = checked_generation(directory, &tx)?;
    let bots = checked_roster(directory, &tx, FILE, "bot", generation.1)?;
    let index = bots
        .iter()
        .position(|record| record["id"] == bot)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such bot"))?;
    let (seq, record): (i64, String) = sql(tx.query_row(
        "SELECT seq, record FROM threads WHERE owner_kind = 'bot' AND owner_id = ?1
         AND thread_id = ?2 AND deleted_at IS NULL",
        (bot, thread),
        |row| Ok((row.get(0)?, row.get(1)?)),
    ))?;
    let mut task: Value = serde_json::from_str(&record)?;
    let mut replacement = bots[index].clone();

    if !update(&mut task, &mut replacement)? {
        return Ok(());
    }
    sql(tx.execute(
        "UPDATE threads SET record = ?3 WHERE owner_kind = 'bot' AND owner_id = ?1
         AND thread_id = ?2 AND deleted_at IS NULL",
        (bot, thread, task.to_string()),
    ))?;
    let staged = stage_roster_change(
        directory,
        &tx,
        generation,
        (Roster::Bots, index),
        replacement,
        vec![UndoRow {
            id: thread.to_owned(),
            prev: Some(PreviousThread {
                kind: ThreadOwnerKind::Bot,
                owner: bot.to_owned(),
                seq,
                record,
            }),
        }],
    )?;
    lease.ensure_current()?;
    sql(tx.commit())?;
    staged.finish(directory, &mut db, checkpoint)
}

/// What Node persists when a person's message starts a turn: when the thread was last asked, and, on the first
/// message of a thread still named "New thread", its title.
pub fn note_bot_thread_asked(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    at: u64,
    text: &str,
) -> io::Result<()> {
    update_bot_turn_record(
        lease,
        bot,
        thread,
        |_| {},
        |task, replacement| {
            let mut changed = false;
            if replacement["threadId"] == thread && replacement.get("mainThreadKept").is_none() {
                replacement["mainThreadKept"] = json!({ "id": thread });
                changed = true;
            }
            for key in ["updatedAt", "lastThreadOrderAt"] {
                if task[key].as_u64().is_none_or(|previous| previous < at) {
                    task[key] = json!(at);
                    changed = true;
                }
            }
            let untitled = matches!(task["title"].as_str(), Some("New thread" | "New task"));
            if untitled
                && task["titleMode"] != "manual"
                && task["titleFromFirstMessage"] != true
                && let Some(title) = first_message_title(text)
            {
                task["title"] = json!(title);
                task["titleFromFirstMessage"] = json!(true);
                task["titleMode"] = json!("automatic");
                changed = true;
            }
            if task["askedAt"].as_u64().is_none_or(|asked| asked < at) {
                task["askedAt"] = json!(at);
                changed = true;
            }
            Ok(changed)
        },
    )
}

/// What Node keeps when rows join a conversation: the newest of their times, and of those that move it to the top,
/// and whether the sender had outside guests in it.
pub fn note_bot_thread_activity(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    (newest, order): (u64, Option<u64>),
    outside: bool,
) -> io::Result<()> {
    update_bot_turn_record(
        lease,
        bot,
        thread,
        |_| {},
        |task, _| {
            let mut changed = false;
            for (key, at) in [("updatedAt", Some(newest)), ("lastThreadOrderAt", order)] {
                if let Some(at) = at
                    && task[key].as_u64().is_none_or(|previous| previous < at)
                {
                    task[key] = json!(at);
                    changed = true;
                }
            }
            if outside && task["outside"] != true {
                task["outside"] = json!(true);
                changed = true;
            }
            Ok(changed)
        },
    )
}

/// Accumulates a completed turn's usage and its latest measured context on the task, as pinned Node does.
pub fn note_bot_thread_usage(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    turn: &Value,
    context_tokens: Option<u64>,
) -> io::Result<()> {
    note_bot_thread_usage_in(lease, bot, thread, turn, (context_tokens, None)).map(drop)
}

/// Drops a thread's context reading after its engine compacted the session; returns the usage as it now stands.
pub fn forget_bot_thread_context_in(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
) -> io::Result<Value> {
    let mut usage = Value::Null;
    update_bot_turn_record(
        lease,
        bot,
        thread,
        |_| {},
        |task, _| {
            if let Some(task) = task.as_object_mut() {
                task.shift_remove("lastContextModel");
            }
            if let Some(held) = task.get_mut("usage").and_then(Value::as_object_mut) {
                held.shift_remove("context");
                usage = task["usage"].clone();
            }
            Ok(true)
        },
    )?;
    Ok(usage)
}

/// `context.1` is the window the engine itself reported, which replaces the one a model's name implies. Returns the
/// task fields it wrote (a null where it removed one).
pub fn note_bot_thread_usage_in(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    turn: &Value,
    (context_tokens, reported_window): (Option<u64>, Option<u64>),
) -> io::Result<serde_json::Map<String, Value>> {
    let mut written = serde_json::Map::new();
    update_bot_turn_record(
        lease,
        bot,
        thread,
        |_| {},
        |task, replacement| {
            let previous = &task["usage"];
            let input = turn["input"].as_u64().unwrap_or(0);
            let output = turn["output"].as_u64().unwrap_or(0);
            let cached = turn["cachedInput"].as_u64();
            let cost = turn["costUsd"].as_f64();
            let previous_cost = previous["costUsd"].as_f64();
            let mut usage = json!({
                "input": previous["input"].as_u64().unwrap_or(0).saturating_add(input),
                "output": previous["output"].as_u64().unwrap_or(0).saturating_add(output),
            });
            if cached.is_some() || previous["cachedInput"].is_number() {
                usage["cachedInput"] = json!(
                    previous["cachedInput"]
                        .as_u64()
                        .unwrap_or(0)
                        .min(previous["input"].as_u64().unwrap_or(0))
                        .saturating_add(cached.unwrap_or(0).min(input))
                );
            }
            usage["costUsd"] = json!(
                cost.map(|cost| previous_cost.unwrap_or(0.0) + cost)
                    .or(previous_cost)
            );
            let billing = match (cost, previous_cost) {
                (None, _) => &previous["billing"],
                (Some(_), None) => &turn["billing"],
                (Some(_), Some(_)) if previous["billing"] == turn["billing"] => {
                    &previous["billing"]
                }
                _ => &json!("mixed"),
            };
            if !billing.is_null() {
                usage["billing"] = billing.clone();
            }
            usage["turns"] = json!(previous["turns"].as_u64().unwrap_or(0) + 1);
            let mut last = json!({ "input": input, "output": output });
            if let Some(cached) = cached {
                last["cachedInput"] = json!(cached.min(input));
            }
            last["costUsd"] = json!(cost);
            usage["lastTurn"] = last;
            let selection = task
                .get("modelSelection")
                .unwrap_or(&replacement["modelSelection"]);
            let model = selection["model"].as_str().unwrap_or("");
            let instance = selection["instanceId"].as_str().unwrap_or("");
            let context_model = format!("{instance}:{model}");
            if let Some(tokens) = context_tokens.filter(|tokens| *tokens > 0) {
                let mut context = json!({ "tokens": tokens });
                let lower = model.to_lowercase();
                if lower.contains("claude")
                    || ["opus", "sonnet", "haiku", "fable"]
                        .iter()
                        .any(|prefix| lower.starts_with(prefix))
                {
                    let million = regex::Regex::new(r"(?:^|[/.])claude-(?:(?:opus|sonnet)-5(?:-5|\.5)|fable-5(?:-2|\.2))$|\[1m\]|-1m\b|1m-context").expect("model window pattern");
                    context["window"] = json!(if million.is_match(&lower) {
                        1_000_000
                    } else {
                        200_000
                    });
                }
                if let Some(window) = reported_window {
                    context["window"] = json!(window);
                }
                usage["context"] = context;
            } else if let Some(context) = previous.get("context") {
                usage["context"] = context.clone();
            }
            task["usage"] = usage;
            if context_tokens.is_some_and(|tokens| tokens > 0) {
                task["lastContextModel"] = json!(context_model);
            } else {
                task.as_object_mut()
                    .expect("task record")
                    .shift_remove("lastContextModel");
            }
            written.insert("usage".into(), task["usage"].clone());
            written.insert(
                "lastContextModel".into(),
                task.get("lastContextModel").cloned().unwrap_or(Value::Null),
            );
            Ok(true)
        },
    )?;
    Ok(written)
}

/// Node's `titleFromMessage` for a plain message; one that opens with a delivery note or a paste wrapper is left untitled.
fn first_message_title(text: &str) -> Option<String> {
    let text = text.trim();
    if text.starts_with("[From ") || text.to_ascii_lowercase().contains("<pasted-text") {
        return None;
    }
    let line = text.lines().next()?.trim();
    if line.is_empty() || line == "New task" {
        return None;
    }
    let mut units = line.encode_utf16();
    if units.clone().count() <= 48 {
        return Some(line.to_owned());
    }
    let kept: Vec<u16> = units.by_ref().take(47).collect();
    Some(format!("{}…", String::from_utf16_lossy(&kept)))
}

/// Pinned Node's `refreshUnsetModelSelections` write: every bot with no model gets the engine default.
/// Format 2 only; a settled folder is left as it is.
pub fn bots_without_model(lease: &WorkspaceLease) -> io::Result<Vec<String>> {
    super::inline::bots_without_model(lease)
}

pub fn give_bots_a_model(lease: &WorkspaceLease, instance: &str, model: &str) -> io::Result<usize> {
    super::inline::give_bots_a_model(lease, &json!({ "instanceId": instance, "model": model }))
}

pub fn apply_bot_thread_selection(
    fields: &mut serde_json::Map<String, Value>,
    task: &Value,
    thread: &str,
    main: &str,
) {
    fields.insert("threadId".into(), json!(thread));
    fields.shift_remove("pinnedMessageId");
    for field in ["resumeCursors", "rewound"] {
        if let Some(value) = task.get(field) {
            fields.insert(field.into(), value.clone());
        } else {
            fields.shift_remove(field);
        }
    }
    let mut kept = json!({"id": main});
    if let Some(choice) = fields.get("mainThreadChoice") {
        kept["under"] = choice.clone();
    }
    fields.insert("mainThreadKept".into(), kept);
}

pub fn set_bot_main_thread(
    lease: &WorkspaceLease,
    bot: &str,
    choice: Option<&str>,
) -> io::Result<()> {
    let directory = lease.directory();
    let mut db = open_settled_registry(directory)?;
    sql(db.pragma_update(None, "synchronous", "FULL"))?;
    sql(db.pragma_update(None, "fullfsync", true))?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let (database, generation) = checked_generation(directory, &tx)?;
    let bots = checked_roster(directory, &tx, FILE, "bot", generation)?;
    let index = bots
        .iter()
        .position(|record| record["id"] == bot)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such bot"))?;
    let mut replacement = bots[index].clone();
    let fields = replacement.as_object_mut().expect("validated bot roster");
    fields.shift_remove("mainThreadKept");
    match choice {
        Some(thread) => {
            if !is_open_main(&tx, bot, thread)? {
                return Err(invalid(
                    "main thread must be an open conversation of the bot",
                ));
            }
            fields.insert("mainThreadChoice".into(), json!(thread));
        }
        None => {
            fields.shift_remove("mainThreadChoice");
        }
    }
    if replacement == bots[index] {
        return Ok(());
    }
    let staged = stage_roster_change(
        directory,
        &tx,
        (database, generation),
        (Roster::Bots, index),
        replacement,
        vec![],
    )?;
    sql(tx.commit())?;
    staged.finish(directory, &mut db, |_| {})
}

fn is_open_main(tx: &Connection, bot: &str, main: &str) -> io::Result<bool> {
    sql(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM threads WHERE owner_kind = 'bot' AND owner_id = ?1
         AND thread_id = ?2 AND deleted_at IS NULL AND json_type(record, '$.archivedAt') IS NULL
         AND json_type(record, '$.routineRunId') IS NULL)",
        (bot, main),
        |row| row.get(0),
    ))
}

pub(super) fn save_metadata_and_main(
    lease: &WorkspaceLease,
    bot: &str,
    thread: &str,
    edit: &super::BotThreadMetadata,
    main: &str,
    checkpoint: impl Fn(Phase),
) -> io::Result<Option<Value>> {
    let directory = lease.directory();
    if super::inline::is_inline(directory)? {
        return super::inline::edit_metadata(lease, bot, thread, edit, Some(main));
    }
    let mut db = open_settled_registry(directory)?;
    sql(db.pragma_update(None, "synchronous", "FULL"))?;
    sql(db.pragma_update(None, "fullfsync", true))?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let (database, generation) = checked_generation(directory, &tx)?;
    let bots = checked_roster(directory, &tx, FILE, "bot", generation)?;
    let index = bots
        .iter()
        .position(|record| record["id"] == bot)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such bot"))?;
    let (seq, record): (i64, String) = sql(tx.query_row(
        "SELECT seq, record FROM threads WHERE owner_kind = 'bot' AND owner_id = ?1
         AND thread_id = ?2 AND deleted_at IS NULL",
        (bot, thread),
        |row| Ok((row.get(0)?, row.get(1)?)),
    ))?;
    let mut changed: serde_json::Map<String, Value> = serde_json::from_str(&record)?;
    edit.apply(&mut changed);
    let title = changed.get("title").cloned();
    let updated = sql(tx.execute(
        "UPDATE threads SET record = ?3 WHERE owner_kind = 'bot' AND owner_id = ?1
         AND thread_id = ?2 AND deleted_at IS NULL",
        (bot, thread, serde_json::to_string(&changed)?),
    ))?;
    if updated != 1 {
        return Err(invalid("archive did not save exactly one conversation"));
    }
    if !is_open_main(&tx, bot, main)? {
        return Err(invalid("replacement main is not an open conversation"));
    }
    let mut replacement = bots[index].clone();
    let mut kept = json!({ "id": main });
    if let Some(choice) = replacement.get("mainThreadChoice") {
        kept["under"] = choice.clone();
    }
    replacement["mainThreadKept"] = kept;
    let rows = vec![UndoRow {
        id: thread.to_owned(),
        prev: Some(PreviousThread {
            kind: ThreadOwnerKind::Bot,
            owner: bot.to_owned(),
            seq,
            record,
        }),
    }];
    let staged = stage_roster_change(
        directory,
        &tx,
        (database, generation),
        (Roster::Bots, index),
        replacement,
        rows,
    )?;
    sql(tx.commit())?;
    staged.finish(directory, &mut db, checkpoint)?;
    Ok(title)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedRoomTask {
    pub thread_id: String,
    title: String,
    created_at: u64,
    updated_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    creation_key: Option<String>,
}

pub enum RoomTaskSave {
    Created(CreatedRoomTask),
    Existing(String),
    DirectMessage,
}

pub fn create_room_task(
    lease: &WorkspaceLease,
    room: &str,
    title: &str,
    activate: bool,
    send_id: Option<DesktopSendId>,
    device: Option<&str>,
) -> io::Result<RoomTaskSave> {
    create_room_task_with_checkpoint(lease, room, title, activate, send_id, device, |_| {})
}

fn create_room_task_with_checkpoint(
    lease: &WorkspaceLease,
    room: &str,
    title: &str,
    activate: bool,
    send_id: Option<DesktopSendId>,
    device: Option<&str>,
    checkpoint: impl Fn(Phase),
) -> io::Result<RoomTaskSave> {
    let directory = lease.directory();
    let mut db = open_settled_registry(directory)?;
    sql(db.pragma_update(None, "synchronous", "FULL"))?;
    sql(db.pragma_update(None, "fullfsync", true))?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let (database, generation) = checked_generation(directory, &tx)?;
    let groups = checked_roster(directory, &tx, "groups.json", "group", generation)?;
    let index = groups
        .iter()
        .position(|record| record["id"] == room)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such channel"))?;
    let mut replacement = groups[index].clone();
    if replacement["dm"] == true {
        return Ok(RoomTaskSave::DirectMessage);
    }
    let creation_key = send_id.map(|id| id.scoped_creation_key(room, device));
    if let Some(key) = &creation_key
        && let Some(id) = existing_task(&tx, "group", room, key)?
    {
        return Ok(RoomTaskSave::Existing(id));
    }
    let created_at = timestamp()?;
    let task = CreatedRoomTask {
        thread_id: Uuid::new_v4().to_string(),
        title: thread_title(title, "New task")?,
        created_at,
        updated_at: created_at,
        creation_key,
    };
    prepend_task(&tx, "group", room, &task.thread_id, &task)?;
    if activate {
        replacement["threadId"] = json!(task.thread_id);
        let fields = replacement.as_object_mut().expect("validated room");
        for field in ["pinnedCwd", "pinnedMessageId", "lastReadMessageId"] {
            fields.shift_remove(field);
        }
    }
    let staged = stage_roster_change(
        directory,
        &tx,
        (database, generation),
        (Roster::Groups, index),
        replacement,
        vec![UndoRow {
            id: task.thread_id.clone(),
            prev: None,
        }],
    )?;
    sql(tx.commit())?;
    staged.finish(directory, &mut db, checkpoint)?;
    Ok(RoomTaskSave::Created(task))
}

pub fn select_room_task(
    lease: &WorkspaceLease,
    room: &str,
    thread: &str,
    last_read: Option<&str>,
) -> io::Result<()> {
    select_room_task_at(lease, room, thread, last_read, |_| {})
}

fn select_room_task_at(
    lease: &WorkspaceLease,
    room: &str,
    thread: &str,
    last_read: Option<&str>,
    checkpoint: impl Fn(Phase),
) -> io::Result<()> {
    let directory = lease.directory();
    let mut db = open_settled_registry(directory)?;
    sql(db.pragma_update(None, "synchronous", "FULL"))?;
    sql(db.pragma_update(None, "fullfsync", true))?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let revision = checked_generation(directory, &tx)?;
    let groups = checked_roster(directory, &tx, "groups.json", "group", revision.1)?;
    let index = groups
        .iter()
        .position(|record| record["id"] == room && record["dm"] != true)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such channel"))?;
    let (seq, record): (i64, String) = sql(tx
        .query_row(
            "SELECT seq, record FROM threads WHERE owner_kind = 'group' AND owner_id = ?1
         AND thread_id = ?2 AND deleted_at IS NULL",
            (room, thread),
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional())?
    .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such channel task"))?;
    let mut changed: serde_json::Map<String, Value> = serde_json::from_str(&record)?;
    changed.insert("unread".into(), Value::Bool(false));
    if let Some(id) = last_read {
        changed.insert("lastReadMessageId".into(), json!(id));
    }
    sql(tx.execute(
        "UPDATE threads SET record = ?3 WHERE owner_kind = 'group' AND owner_id = ?1
         AND thread_id = ?2 AND deleted_at IS NULL",
        (room, thread, serde_json::to_string(&changed)?),
    ))?;
    let unread: bool = sql(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM threads WHERE owner_kind = 'group' AND owner_id = ?1
         AND deleted_at IS NULL AND json_extract(record, '$.unread') = 1)",
        [room],
        |row| row.get(0),
    ))?;
    let mut replacement = groups[index].clone();
    let fields = replacement.as_object_mut().expect("validated room");
    fields.insert("threadId".into(), json!(thread));
    fields.insert("unread".into(), Value::Bool(unread));
    for field in ["pinnedCwd", "pinnedMessageId", "lastReadMessageId"] {
        match changed.get(field) {
            Some(value) => {
                fields.insert(field.into(), value.clone());
            }
            None => {
                fields.shift_remove(field);
            }
        }
    }
    let undo = UndoRow {
        id: thread.to_owned(),
        prev: Some(PreviousThread {
            kind: ThreadOwnerKind::Group,
            owner: room.to_owned(),
            seq,
            record,
        }),
    };
    let staged = stage_roster_change(
        directory,
        &tx,
        revision,
        (Roster::Groups, index),
        replacement,
        vec![undo],
    )?;
    sql(tx.commit())?;
    staged.finish(directory, &mut db, checkpoint)
}

/// What Node keeps when rows join a room's conversation: the newest times it works out, which the row takes where it differs.
pub fn note_room_thread_activity(
    lease: &WorkspaceLease,
    room: &str,
    thread: &str,
    (updated, ordered): (Option<u64>, Option<u64>),
) -> io::Result<()> {
    edit_room_task(lease, room, thread, |task| {
        let mut changed = false;
        for (key, at) in [("updatedAt", updated), ("lastThreadOrderAt", ordered)] {
            if let Some(at) = at
                && task[key].as_u64() != Some(at)
            {
                task[key] = json!(at);
                changed = true;
            }
        }
        changed
    })
}

/// A room a send makes, at the front of the list with its first task, as Node's `createGroup` stores it. `room` is the record
/// without its tasks.
pub fn create_room(
    lease: &WorkspaceLease,
    room: &serde_json::Map<String, Value>,
    task: &serde_json::Map<String, Value>,
) -> io::Result<()> {
    lease.ensure_current()?;
    let directory = lease.directory();
    let id = room["id"]
        .as_str()
        .ok_or_else(|| invalid("a room needs an ID"))?;
    let thread = task["threadId"]
        .as_str()
        .ok_or_else(|| invalid("a task needs a thread ID"))?;
    if inline::is_inline(directory)? {
        let mut record = serde_json::Map::new();
        for (key, value) in room {
            if key == "setupCompletedAt" {
                record.insert("tasks".into(), json!([task]));
            }
            record.insert(key.clone(), value.clone());
        }
        return lifecycle::insert_group(lease, id, Value::Object(record));
    }
    let mut db = open_settled_registry(directory)?;
    sql(db.pragma_update(None, "synchronous", "FULL"))?;
    sql(db.pragma_update(None, "fullfsync", true))?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let (database, generation) = checked_generation(directory, &tx)?;
    checked_roster(directory, &tx, FILE, "bot", generation)?;
    let groups = checked_roster(directory, &tx, "groups.json", "group", generation)?;
    if groups.iter().any(|group| group["id"] == id) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "room exists"));
    }
    sql(tx.execute(
        "INSERT INTO threads(thread_id, owner_kind, owner_id, seq, record) VALUES (?1, 'group', ?2, 0, ?3)",
        params![thread, id, Value::Object(task.clone()).to_string()],
    ))?;
    let next = generation + 1;
    let mut record = Value::Object(room.clone());
    record["threadsIn"] = json!({ "generation": next });
    let (roster, file) = stage_roster(directory, Roster::Groups, &[record.to_string()], false)?;
    let mut history = history_for(&tx, Roster::Groups)?;
    history.retain(|entry| entry.hash != file.pending_hash);
    history.push(HashEntry {
        hash: file.pending_hash.clone(),
        state: HashState::Pending,
    });
    write_history(&tx, Roster::Groups, &history)?;
    let undo = Undo {
        rust_bot_append: 5,
        rust_previous_hash: None,
        files: vec![file],
        rows: vec![UndoRow {
            id: thread.to_owned(),
            prev: None,
        }],
        tombstones: [],
        rust_department: None,
    };
    let marker = Generation::new(database, next).stage(directory)?;
    sql(tx.execute(
        "INSERT INTO registry_meta(key, value) VALUES ('undo', ?1)",
        [serde_json::to_string(&undo)?],
    ))?;
    set_generation(&tx, next)?;
    sql(tx.commit())?;
    StagedRosterChange {
        kind: Roster::Groups,
        marker,
        roster,
    }
    .finish(directory, &mut db, |_| {})
}

pub(super) fn append_room_task_inline(
    lease: &WorkspaceLease,
    room: &str,
    record: &Value,
) -> io::Result<()> {
    let mut found = false;
    lifecycle::edit_groups(lease, |group| {
        if group["id"] != room {
            return false;
        }
        let Some(tasks) = group["tasks"].as_array_mut() else {
            return false;
        };
        tasks.push(record.clone());
        found = true;
        true
    })?;
    found
        .then_some(())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such channel"))
}

pub(super) fn prepend_room_task_inline(
    lease: &WorkspaceLease,
    room: &str,
    record: &Value,
) -> io::Result<()> {
    let mut found = false;
    lifecycle::edit_groups(lease, |group| {
        if group["id"] != room {
            return false;
        }
        let Some(tasks) = group["tasks"].as_array_mut() else {
            return false;
        };
        tasks.insert(0, record.clone());
        found = true;
        true
    })?;
    found
        .then_some(())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such channel"))
}

/// A time limit a room's conversation lacks takes the sender's, as Node's `patchGroupTask` does.
pub fn adopt_room_turn_timeout(
    lease: &WorkspaceLease,
    room: &str,
    thread: &str,
    minutes: u64,
) -> io::Result<()> {
    edit_room_task(lease, room, thread, |task| {
        task["turnTimeoutMinutes"] = json!(minutes);
        true
    })
}

/// A room's audience floor, narrowed by a send's settings as Node's `patchGroup` does.
pub fn adopt_room_audience_floor(
    lease: &WorkspaceLease,
    room: &str,
    floor: &Value,
) -> io::Result<()> {
    lease.ensure_current()?;
    lifecycle::edit_groups(lease, |group| {
        let wanted = group["id"] == room;
        if wanted {
            group["audienceFloor"] = floor.clone();
        }
        wanted
    })
}

/// Fields of one of a room's conversations; a null removes one.
pub fn patch_room_task(
    lease: &WorkspaceLease,
    room: &str,
    thread: &str,
    fields: &serde_json::Map<String, Value>,
) -> io::Result<()> {
    edit_room_task(lease, room, thread, |task| {
        let Some(task) = task.as_object_mut() else {
            return false;
        };
        let mut changed = false;
        for (key, value) in fields {
            if value.is_null() {
                changed |= task.shift_remove(key).is_some();
            } else if task.get(key) != Some(value) {
                task.insert(key.clone(), value.clone());
                changed = true;
            }
        }
        changed
    })
}

fn edit_room_task(
    lease: &WorkspaceLease,
    room: &str,
    thread: &str,
    edit: impl Fn(&mut Value) -> bool,
) -> io::Result<()> {
    lease.ensure_current()?;
    let directory = lease.directory();
    if inline::is_inline(directory)? {
        return lifecycle::edit_groups(lease, |group| {
            group["id"] == room
                && group["tasks"]
                    .as_array_mut()
                    .and_then(|tasks| tasks.iter_mut().find(|task| task["threadId"] == thread))
                    .is_some_and(&edit)
        });
    }
    let mut db = open_settled_registry(directory)?;
    sql(db.pragma_update(None, "synchronous", "FULL"))?;
    sql(db.pragma_update(None, "fullfsync", true))?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let revision = checked_generation(directory, &tx)?;
    let groups = checked_roster(directory, &tx, "groups.json", "group", revision.1)?;
    let index = groups
        .iter()
        .position(|record| record["id"] == room)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such channel"))?;
    let (seq, record): (i64, String) = sql(tx.query_row(
        "SELECT seq, record FROM threads WHERE owner_kind = 'group' AND owner_id = ?1
         AND thread_id = ?2 AND deleted_at IS NULL",
        (room, thread),
        |row| Ok((row.get(0)?, row.get(1)?)),
    ))?;
    let mut task: Value = serde_json::from_str(&record)?;
    let changed = edit(&mut task);
    if !changed {
        return Ok(());
    }
    sql(tx.execute(
        "UPDATE threads SET record = ?3 WHERE owner_kind = 'group' AND owner_id = ?1
         AND thread_id = ?2 AND deleted_at IS NULL",
        (room, thread, task.to_string()),
    ))?;
    let undo = UndoRow {
        id: thread.to_owned(),
        prev: Some(PreviousThread {
            kind: ThreadOwnerKind::Group,
            owner: room.to_owned(),
            seq,
            record,
        }),
    };
    let staged = stage_roster_change(
        directory,
        &tx,
        revision,
        (Roster::Groups, index),
        groups[index].clone(),
        vec![undo],
    )?;
    sql(tx.commit())?;
    staged.finish(directory, &mut db, |_| {})
}

pub(super) struct StagedRosterChange {
    kind: Roster,
    marker: NamedTempFile,
    roster: NamedTempFile,
}

impl StagedRosterChange {
    pub(super) fn finish(
        self,
        directory: &Path,
        db: &mut Connection,
        checkpoint: impl Fn(Phase),
    ) -> io::Result<()> {
        checkpoint(Phase::RowsCommitted);
        if let Err(error) = publish(self.marker, directory, GENERATION) {
            return abandon(directory, db, error);
        }
        if let Err(error) = self.roster.persist(directory.join(self.kind.file())) {
            return abandon(directory, db, error.error);
        }
        checkpoint(Phase::RosterPublished);
        recover_append(directory, db)
    }
}

pub(super) fn stage_selected_task(
    directory: &Path,
    tx: &rusqlite::Transaction<'_>,
    generation: (String, u64),
    index: usize,
    replacement: Value,
    thread_id: &str,
) -> io::Result<StagedRosterChange> {
    stage_roster_change(
        directory,
        tx,
        generation,
        (Roster::Bots, index),
        replacement,
        vec![UndoRow {
            id: thread_id.into(),
            prev: None,
        }],
    )
}

fn stage_roster_change(
    directory: &Path,
    tx: &rusqlite::Transaction<'_>,
    (database, generation): (String, u64),
    (kind, index): (Roster, usize),
    mut replacement: Value,
    rows: Vec<UndoRow>,
) -> io::Result<StagedRosterChange> {
    let next = generation + 1;
    replacement["threadsIn"]["generation"] = json!(next);
    let record = replacement.to_string();
    let previous_text =
        read_roster(directory, kind)?.ok_or_else(|| invalid("missing workspace roster"))?;
    let previous: Vec<&RawValue> = serde_json::from_str(&previous_text)?;
    let mut records: Vec<_> = previous.iter().map(|raw| raw.get()).collect();
    let prior = roster_hash(&records);
    records[index] = &record;
    let new_hash = roster_hash(&records);
    let staged = stage_roster_records(directory, &records)?;
    let mut history = history_for(tx, kind)?;
    history.retain(|entry| entry.hash != new_hash);
    history.push(HashEntry {
        hash: new_hash.clone(),
        state: HashState::Pending,
    });
    write_history(tx, kind, &history)?;
    let undo = Undo {
        rust_bot_append: match kind {
            Roster::Groups if matches!(rows.as_slice(), [UndoRow { prev: Some(_), .. }]) => 6,
            Roster::Groups => 5,
            Roster::Bots if rows.is_empty() => 3,
            Roster::Bots => 4,
        },
        rust_previous_hash: None,
        files: vec![UndoFile {
            file: kind,
            pending_hash: new_hash,
            previous_text: None,
            rust_previous_hash: Some(prior),
        }],
        rows,
        tombstones: [],
        rust_department: None,
    };
    let marker = Generation::new(database, next).stage(directory)?;
    sql(tx.execute(
        "INSERT INTO registry_meta(key, value) VALUES ('undo', ?1)",
        [serde_json::to_string(&undo)?],
    ))?;
    set_generation(tx, next)?;
    Ok(StagedRosterChange {
        kind,
        marker,
        roster: staged,
    })
}

#[derive(PartialEq, Eq)]
pub(super) enum Phase {
    RowsCommitted,
    RosterPublished,
    RoomsPublished,
    DepartmentRegistered,
}

fn append<T>(
    lease: &mut WorkspaceLease,
    drafts: &[BotDraft<'_>],
    model: &ModelChoice<'_>,
    team: Option<&TeamBatch<'_>>,
    prepare: impl FnOnce(Option<String>, Vec<CreatedBot>, Vec<Value>) -> io::Result<T>,
    checkpoint: impl Fn(Phase),
) -> io::Result<T> {
    if drafts.is_empty()
        || drafts.len() > MAX_BATCH
        || model.instance_id.trim().is_empty()
        || model.model.trim().is_empty()
        || drafts.iter().any(|draft| !valid(draft))
    {
        return Err(invalid("invalid personal bot batch"));
    }
    if super::inline::is_inline(lease.directory())? {
        return inline_batch::append(lease, drafts, model, team, prepare, checkpoint);
    }
    let directory = lease.directory();
    let mut db = open_settled_registry(directory)?;
    sql(db.pragma_update(None, "synchronous", "FULL"))?;
    sql(db.pragma_update(None, "fullfsync", true))?;
    recover_append(directory, &mut db)?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let (database, generation) = checked_generation(directory, &tx)?;
    let roster = checked_roster(directory, &tx, FILE, "bot", generation)?;
    let groups = checked_roster(directory, &tx, "groups.json", "group", generation)?;
    let mut occupied: HashSet<String> = roster
        .iter()
        .filter_map(|record| {
            record["name"]
                .as_str()
                .map(|name| name.trim().to_lowercase())
        })
        .collect();
    let department = team
        .map(|team| {
            let (name, rooms, leader) = (team.department, team.rooms, team.leader);
            if name.trim().is_empty()
                || rooms.len() > 30
                || rooms.iter().any(|room| !valid_room(room, drafts.len()))
                || leader.is_some_and(|leader| leader >= drafts.len())
            {
                return Err(invalid("invalid department batch"));
            }
            let known = departments::department_names(lease)?;
            let mut occupied = known
                .iter()
                .map(String::as_str)
                .chain(
                    roster
                        .iter()
                        .chain(&groups)
                        .filter_map(|record| record["section"].as_str()),
                )
                .map(|name| name.trim().to_lowercase())
                .collect();
            Ok::<_, io::Error>(Department::new(
                available_name(name, &mut occupied, 60),
                team.brief,
            ))
        })
        .transpose()?;
    let staged_department = match &department {
        Some(department) => department.stage(directory)?,
        None => None,
    };

    let time = timestamp()?;
    let next = generation + 1;
    let install_id = Uuid::new_v4().to_string();
    let mut bots = Vec::with_capacity(drafts.len());
    let mut records = Vec::with_capacity(drafts.len());
    for (index, draft) in drafts.iter().enumerate() {
        let id = Uuid::new_v4();
        let thread_id = Uuid::new_v4();
        let name = available_name(draft.name, &mut occupied, 100);
        let thread = json!({
            "threadId": thread_id.to_string(), "title": "New thread",
            "createdAt": time, "updatedAt": time, "resumeCursors": {}, "unread": false,
            "approvalMode": "ask", "autoApprove": false, "alwaysAllow": [],
        });
        sql(tx.execute(
            "INSERT INTO threads(thread_id, owner_kind, owner_id, seq, record)
             VALUES (?1, 'bot', ?2, 0, ?3)",
            params![thread_id.to_string(), id.to_string(), thread.to_string()],
        ))?;
        let mut record = json!({
            "id": id.to_string(), "threadId": thread_id.to_string(), "name": name,
            "title": draft.title.trim(), "description": draft.description.trim(),
            "soul": draft.soul, "soulHash": format!("{:x}", Sha256::digest(draft.soul.as_bytes())),
            "color": draft.color, "notifications": true, "modelSelection": model,
            "composio": false, "connectorTools": {}, "mcpServers": [],
            "approvalMode": "ask", "autoApprove": false, "createdAt": time,
            "threadsIn": { "generation": next },
        });
        if let Some(department) = &department {
            record["section"] = json!(department.name);
            if team.and_then(|team| team.leader) == Some(index) {
                record["chiefOfStaff"] = json!(true);
                record["hidden"] = json!(false);
            }
        }
        if let Some(expression) = draft.mascot_expression {
            record["mascotExpression"] = json!(expression);
        }
        if let Some(body) = draft.mascot_body {
            record["mascotBody"] = json!(body);
        }
        if let Some(picture) = &draft.picture {
            record["avatarUrl"] = json!(picture.url);
            record["avatarCrop"] = json!(picture.crop);
        }
        if let Some(package) = &draft.package {
            let mut installed = json!({
                "id": package.id, "name": package.name, "release": package.release,
                "requiredApps": package.required_apps, "source": "file",
                "installId": install_id, "agentKey": package.agent_key,
            });
            if let Some(suggestion) = package.suggested_approval {
                installed["suggestedApproval"] = json!(suggestion);
            }
            record["installedPackage"] = installed;
        }
        records.push(record.to_string());
        record["tasks"] = json!([thread]);
        bots.push(CreatedBot {
            id,
            thread_id,
            name,
            record,
        });
    }
    let mut room_records = Vec::new();
    let mut room_views = Vec::new();
    let mut undo_rows: Vec<_> = bots
        .iter()
        .map(|bot| UndoRow {
            id: bot.thread_id.to_string(),
            prev: None,
        })
        .collect();
    if let (Some(team), Some(department)) = (team, &department) {
        for room in team.rooms {
            let (thread, record, view) =
                stage_room(&tx, room, &bots, &department.name, time, next)?;
            undo_rows.push(UndoRow {
                id: thread.to_string(),
                prev: None,
            });
            room_records.push(record);
            room_views.push(view);
        }
    }
    let multiple = !room_records.is_empty();
    let (mut stages, mut files) = (Vec::new(), Vec::new());
    for (kind, records) in [(Roster::Bots, records), (Roster::Groups, room_records)] {
        if records.is_empty() {
            continue;
        }
        let (stage, entry) = stage_roster(directory, kind, &records, multiple)?;
        let mut history = history_for(&tx, kind)?;
        history.retain(|old| old.hash != entry.pending_hash);
        history.push(HashEntry {
            hash: entry.pending_hash.clone(),
            state: HashState::Pending,
        });
        write_history(&tx, kind, &history)?;
        files.push(entry);
        stages.push((kind, stage));
    }
    let marker = Generation::new(database, next).stage(directory)?;
    let section = department
        .as_ref()
        .map(|department| department.name.clone());
    let undo = Undo {
        rust_bot_append: 2,
        rust_previous_hash: None,
        files,
        rows: undo_rows,
        tombstones: [],
        rust_department: department,
    };
    let prepared = prepare(section, bots, room_views)?;
    sql(tx.execute(
        "INSERT INTO registry_meta(key, value) VALUES ('undo', ?1)",
        [serde_json::to_string(&undo)?],
    ))?;
    set_generation(&tx, next)?;
    sql(tx.commit())?;
    checkpoint(Phase::RowsCommitted);

    if let Err(error) = publish(marker, directory, GENERATION) {
        return abandon(directory, &mut db, error);
    }
    for (kind, staged) in stages {
        if let Err(error) = publish(staged, directory, kind.file()) {
            return abandon(directory, &mut db, error);
        }
        checkpoint(if kind == Roster::Bots {
            Phase::RosterPublished
        } else {
            Phase::RoomsPublished
        });
    }
    if let Some(staged) = staged_department {
        if Department::publish(staged, directory).is_err() {
            recover_append(directory, &mut db)?;
            return Ok(prepared);
        }
        checkpoint(Phase::DepartmentRegistered);
    }
    recover_append(directory, &mut db)?;
    Ok(prepared)
}

fn valid(draft: &BotDraft<'_>) -> bool {
    let name = draft.name.trim();
    !name.is_empty()
        && !name.contains(line_break)
        && name.encode_utf16().count() <= 100
        && draft.title.trim().encode_utf16().count() <= 200
        && !draft.title.trim().contains(line_break)
        && draft.description.trim().encode_utf16().count() <= 4_000
        && draft
            .mascot_expression
            .is_none_or(|expression| expression.encode_utf16().count() <= 80)
        && draft
            .mascot_body
            .is_none_or(|body| body.encode_utf16().count() <= 40)
        && draft.picture.is_none_or(|picture| {
            crate::settings_status::stored_avatar_url(picture.url)
                && matches!(picture.crop, "circle" | "rounded" | "square")
        })
        && draft.soul.len() <= 24_000
        && matches!(
            draft.color,
            "green"
                | "blue"
                | "red"
                | "orange"
                | "purple"
                | "cyan"
                | "pink"
                | "yellow"
                | "teal"
                | "coral"
                | "silver"
                | "chrome"
        )
}

fn valid_room(room: &RoomDraft, bot_count: usize) -> bool {
    let members: HashSet<_> = room.member_indexes.iter().copied().collect();
    let responder = match room.responder {
        RoomResponder::Member(index) | RoomResponder::Auto(Some(index)) => Some(index),
        _ => None,
    };
    !room.name.trim().is_empty()
        && room.name.encode_utf16().count() <= 100
        && room.bulletin.encode_utf16().count() <= 12_000
        && !members.is_empty()
        && members.len() == room.member_indexes.len()
        && members.iter().all(|&index| index < bot_count)
        && responder.is_none_or(|index| members.contains(&index))
}

fn stage_room(
    tx: &Connection,
    room: &RoomDraft,
    bots: &[CreatedBot],
    section: &str,
    time: u64,
    generation: u64,
) -> io::Result<(Uuid, String, Value)> {
    let id = Uuid::new_v4();
    let thread_id = Uuid::new_v4();
    let thread = json!({
        "threadId": thread_id.to_string(), "title": "New task", "createdAt": time, "updatedAt": time,
    });
    sql(tx.execute(
        "INSERT INTO threads(thread_id, owner_kind, owner_id, seq, record) VALUES (?1, 'group', ?2, 0, ?3)",
        params![thread_id.to_string(), id.to_string(), thread.to_string()],
    ))?;
    let bot_id = |index: usize| bots[index].id.to_string();
    let members: Vec<_> = room
        .member_indexes
        .iter()
        .map(|&index| bot_id(index))
        .collect();
    let responder = match room.responder {
        RoomResponder::Mentions => json!({ "kind": "mentions" }),
        RoomResponder::Everyone => json!({ "kind": "everyone" }),
        RoomResponder::Member(index) => json!({ "kind": "member", "botId": bot_id(index) }),
        RoomResponder::Auto(Some(index)) => {
            json!({ "kind": "auto", "fallbackBotId": bot_id(index) })
        }
        RoomResponder::Auto(None) => json!({ "kind": "auto" }),
    };
    let mut group = json!({
        "id": id.to_string(), "threadId": thread_id.to_string(), "name": room.name.trim(), "memberIds": members,
        "defaultResponder": responder, "bulletin": room.bulletin, "unread": false, "busyBotId": null,
        "createdAt": time, "section": section, "setupCompletedAt": time, "setupSkippedAt": null,
        "threadsIn": { "generation": generation },
    });
    let record = group.to_string();
    group["tasks"] = json!([thread]);
    Ok((thread_id, record, group))
}

fn line_break(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

fn available_name(name: &str, occupied: &mut HashSet<String>, limit: usize) -> String {
    let name = name.trim();
    let cut = |limit| {
        name.chars()
            .scan(limit, |remaining: &mut usize, c| {
                *remaining = remaining.checked_sub(c.len_utf16())?;
                Some(c)
            })
            .collect::<String>()
    };
    let base = cut(limit);
    if occupied.insert(base.to_lowercase()) {
        return base;
    }
    for number in 2.. {
        let suffix = format!(" {number}");
        let prefix = cut(limit - suffix.len());
        let candidate = format!("{}{suffix}", prefix.trim_end());
        if occupied.insert(candidate.to_lowercase()) {
            return candidate;
        }
    }
    unreachable!()
}

fn read_roster(directory: &Path, kind: Roster) -> io::Result<Option<String>> {
    use std::io::Read;
    let mut text = String::new();
    match File::open(directory.join(kind.file())) {
        Ok(file) => file.take(MAX_ROSTER + 1).read_to_string(&mut text)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if text.len() as u64 > MAX_ROSTER {
        return Err(invalid("roster exceeds the supported write size"));
    }
    Ok(Some(text))
}

#[cfg(test)]
fn roster(directory: &Path) -> io::Result<String> {
    Ok(read_roster(directory, Roster::Bots)?.unwrap_or_else(|| "[]".into()))
}

fn stage_roster(
    directory: &Path,
    kind: Roster,
    appended: &[String],
    keep_previous_text: bool,
) -> io::Result<(NamedTempFile, UndoFile)> {
    let previous_text = read_roster(directory, kind)?;
    let previous: Vec<&RawValue> = serde_json::from_str(previous_text.as_deref().unwrap_or("[]"))?;
    let records: Vec<_> = appended
        .iter()
        .rev()
        .map(String::as_str)
        .chain(previous.iter().map(|record| record.get()))
        .collect();
    let staged = stage_roster_records(directory, &records)?;
    let previous_hash = roster_hash(
        &previous
            .iter()
            .map(|record| record.get())
            .collect::<Vec<_>>(),
    );
    Ok((
        staged,
        UndoFile {
            file: kind,
            pending_hash: roster_hash(&records),
            rust_previous_hash: Some(previous_hash),
            previous_text: if keep_previous_text {
                previous_text
            } else {
                None
            },
        },
    ))
}

fn stage_roster_records(directory: &Path, records: &[&str]) -> io::Result<NamedTempFile> {
    let bytes = records.iter().map(|record| record.len() + 1).sum::<usize>() + 2;
    if bytes as u64 > MAX_ROSTER {
        return Err(invalid("roster exceeds the supported write size"));
    }
    let mut staged = NamedTempFile::new_in(directory)?;
    {
        let mut written = BufWriter::new(staged.as_file_mut());
        written.write_all(b"[")?;
        for (index, record) in records.iter().enumerate() {
            if index != 0 {
                written.write_all(b",")?;
            }
            written.write_all(record.as_bytes())?;
        }
        written.write_all(b"]\n")?;
        written.flush()?;
    }
    staged.as_file().sync_all()?;
    Ok(staged)
}

fn roster_hash(records: &[&str]) -> String {
    let mut folded = Sha256::new();
    folded.update(format!("{}\0", records.len()));
    for record in records {
        let mut owner = Sha256::new();
        owner.update(b"N\0");
        owner.update(record.as_bytes());
        folded.update(STANDARD.encode(owner.finalize()));
    }
    format!("{:x}", folded.finalize())
}

fn text_hash(text: Option<&str>) -> io::Result<String> {
    let records: Vec<&RawValue> = serde_json::from_str(text.unwrap_or("[]"))?;
    Ok(roster_hash(
        &records
            .iter()
            .map(|record| record.get())
            .collect::<Vec<_>>(),
    ))
}

fn history_for(db: &Connection, kind: Roster) -> io::Result<Vec<HashEntry>> {
    meta(db, kind.history())?
        .map(|text| serde_json::from_str(&text).map_err(Into::into))
        .transpose()
        .map(Option::unwrap_or_default)
}

fn write_history(db: &Connection, kind: Roster, history: &[HashEntry]) -> io::Result<()> {
    sql(db.execute(
        "INSERT INTO registry_meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        (
            kind.history(),
            serde_json::to_string(&history[history.len().saturating_sub(8)..])?,
        ),
    ))?;
    Ok(())
}

fn publish(file: NamedTempFile, directory: &Path, name: &str) -> io::Result<()> {
    file.persist(directory.join(name))
        .map_err(|error| error.error)?;
    File::open(directory)?.sync_all()
}

fn abandon<T>(directory: &Path, db: &mut Connection, error: io::Error) -> io::Result<T> {
    recover_append(directory, db)?;
    Err(error)
}

fn own_thread_id(id: &str) -> bool {
    (8..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn recover_append(directory: &Path, db: &mut Connection) -> io::Result<()> {
    let Some(raw) = meta(db, "undo")? else {
        return Ok(());
    };
    let journal: serde_json::Map<String, Value> = serde_json::from_str(&raw)
        .map_err(|_| invalid("workspace has pending registry recovery"))?;
    if !journal.contains_key("rustBotAppend") {
        return node_undo::settle(directory, db, &raw);
    }
    let undo: Undo = serde_json::from_str(&raw)
        .map_err(|_| invalid("workspace has pending registry recovery"))?;
    let valid_format = match (undo.rust_bot_append, undo.files.as_slice()) {
        (1, [bots]) => bots.file == Roster::Bots && undo.rust_previous_hash.is_some(),
        (2, [bots]) => bots.file == Roster::Bots,
        (2, [bots, groups]) => {
            bots.file == Roster::Bots
                && groups.file == Roster::Groups
                && undo.rust_department.is_some()
        }
        (3 | 4, [bots]) => bots.file == Roster::Bots && undo.rust_department.is_none(),
        (5 | 6, [groups]) => groups.file == Roster::Groups && undo.rust_department.is_none(),
        _ => false,
    };
    let valid_rows = match undo.rust_bot_append {
        3 => undo.rows.is_empty(),
        4 => matches!(
            undo.rows.as_slice(),
            [UndoRow {
                prev: None
                    | Some(PreviousThread {
                        kind: ThreadOwnerKind::Bot,
                        ..
                    }),
                ..
            }]
        ),
        6 => matches!(
            undo.rows.as_slice(),
            [UndoRow {
                prev: Some(PreviousThread {
                    kind: ThreadOwnerKind::Group,
                    ..
                }),
                ..
            }]
        ),
        5 => matches!(undo.rows.as_slice(), [UndoRow { prev: None, .. }]),
        _ => {
            (1..=MAX_BATCH + 30).contains(&undo.rows.len())
                && undo.rows.iter().all(|row| row.prev.is_none())
        }
    };
    if !valid_format || !valid_rows || undo.rows.iter().any(|row| !own_thread_id(&row.id)) {
        return Err(invalid("invalid bot append journal"));
    }
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let (_, generation) = registry_generation(directory, &tx)?;
    let mut resolved = Vec::with_capacity(undo.files.len());
    for file in undo.files {
        let prior_hash = file
            .rust_previous_hash
            .as_deref()
            .or(undo.rust_previous_hash.as_deref())
            .ok_or_else(|| invalid("append journal lacks its previous roster hash"))?;
        let text = read_roster(directory, file.file)?;
        let observed = text_hash(text.as_deref())?;
        let published = text.is_some() && observed == file.pending_hash;
        if !published && observed != prior_hash {
            return Err(invalid(
                "append journal does not match the workspace roster",
            ));
        }
        let history = history_for(&tx, file.file)?;
        let pending = history
            .iter()
            .position(|entry| {
                entry.hash == file.pending_hash && matches!(entry.state, HashState::Pending)
            })
            .ok_or_else(|| invalid("append journal hash is missing"))?;
        resolved.push((file, published, history, pending));
    }
    let complete = resolved.iter().all(|(_, published, _, _)| *published);
    if complete {
        File::open(directory)?.sync_all()?;
        if let Some(department) = undo.rust_department {
            department.ensure_registered(directory)?;
        }
    } else {
        for (file, published, _, _) in &resolved {
            if !published {
                continue;
            }
            let previous = file.previous_text.as_deref();
            if file.rust_previous_hash.as_deref() != Some(text_hash(previous)?.as_str()) {
                return Err(invalid("append journal previous roster was altered"));
            }
            match previous {
                Some(text) => {
                    let mut staged = NamedTempFile::new_in(directory)?;
                    staged.write_all(text.as_bytes())?;
                    staged.as_file().sync_all()?;
                    publish(staged, directory, file.file.file())?;
                }
                None => {
                    fs::remove_file(directory.join(file.file.file()))?;
                    File::open(directory)?.sync_all()?;
                }
            }
        }
        for row in undo.rows {
            if let Some(prev) = row.prev {
                let count = sql(tx.execute(
                    "UPDATE threads SET record = ?4 WHERE thread_id = ?1 AND owner_kind = ?5
                     AND owner_id = ?2 AND seq = ?3 AND deleted_at IS NULL",
                    (
                        row.id,
                        prev.owner,
                        prev.seq,
                        prev.record,
                        prev.kind.as_str(),
                    ),
                ))?;
                if count != 1 {
                    return Err(invalid("registry undo row no longer matches its owner"));
                }
            } else {
                sql(tx.execute("DELETE FROM threads WHERE thread_id = ?1", [row.id]))?;
            }
        }
        let next = generation
            .checked_add(1)
            .filter(|value| *value <= MAX_GENERATION)
            .ok_or_else(|| invalid("registry generation exhausted"))?;
        set_generation(&tx, next)?;
    }
    for (file, _, mut history, pending) in resolved {
        if complete {
            history[pending].state = HashState::Accepted;
        } else {
            history.remove(pending);
        }
        write_history(&tx, file.file, &history)?;
    }
    sql(tx.execute("DELETE FROM registry_meta WHERE key = 'undo'", []))?;
    sql(tx.commit())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const DRAFT: BotDraft<'_> = BotDraft {
        name: "Rollback bot",
        title: "Imported helper",
        description: "Works in an isolated fixture",
        soul: "Read the existing workspace before writing.",
        color: "purple",
        mascot_expression: None,
        mascot_body: None,
        picture: None,
        package: None,
    };

    const MODEL: ModelChoice<'_> = ModelChoice {
        instance_id: "claude",
        model: "claude-sonnet-5",
    };

    fn node(dir: &Path, operation: &str, title: &str) -> Value {
        let result = Command::new("node")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", dir)
            .env("OMB_DATA_DIR", dir)
            .env("OMB_THREAD_ROWS", "off")
            .arg(crate::test_upstream::root().join("backend/rust/tests/fixtures/task-rollback.mjs"))
            .arg(dir)
            .args([operation, title])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_str(
            String::from_utf8(result.stdout)
                .unwrap()
                .lines()
                .last()
                .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn owner_deletion_recovers_at_each_commit_point_in_either_backend() {
        for use_node in [false, true] {
            for (phase, accepted) in [
                (Phase::RowsCommitted, false),
                (Phase::RosterPublished, true),
            ] {
                let directory = tempfile::tempdir().unwrap();
                let seed = node(directory.path(), "seed", "");
                let bot = seed["bot"].as_str().unwrap();
                let mut held = WorkspaceLease::acquire(directory.path()).unwrap();
                let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    lifecycle::delete(&mut held, bot, |at| {
                        if at == phase {
                            panic!("fixture crash");
                        }
                    })
                    .unwrap();
                }));
                assert!(crashed.is_err());
                drop(held);
                if use_node {
                    let reopened = node(directory.path(), "inspect-bot-roster", "");
                    assert_eq!(
                        reopened["bots"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|record| record["id"] == bot),
                        !accepted
                    );
                } else {
                    let mut held = WorkspaceLease::acquire(directory.path()).unwrap();
                    recover_pending_bot_append(&mut held).unwrap();
                    validate_task_workspace(&held).unwrap();
                    let bots =
                        crate::registry::read_leased_part(&held, crate::registry::Part::Bots)
                            .unwrap();
                    assert_eq!(
                        bots.as_array()
                            .unwrap()
                            .iter()
                            .any(|record| record["id"] == bot),
                        !accepted
                    );
                }
                let database = Connection::open(directory.path().join("registry.db")).unwrap();
                assert_eq!(meta(&database, "undo").unwrap(), None);
                let removed: i64 = database
                    .query_row(
                        "SELECT COUNT(*) FROM tombstones WHERE kind = 'bot' AND id = ?1",
                        [bot],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(removed, i64::from(accepted));
                let rows: i64 = database
                    .query_row(
                        "SELECT COUNT(*) FROM threads WHERE owner_kind = 'bot' AND owner_id = ?1",
                        [bot],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(rows > 0, !accepted);
            }
        }
    }

    #[test]
    fn inline_turn_records_usage_context_and_node_field_order() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("data-format.json"), r#"{"format":2}"#).unwrap();
        fs::write(dir.path().join("bots.json"), r#"[{"id":"bot","threadId":"thread","modelSelection":{"instanceId":"claude","model":"claude-opus-5"},"tasks":[{"threadId":"thread","title":"New thread","createdAt":1,"updatedAt":1,"resumeCursors":{},"unread":false}]}]"#).unwrap();
        let lease = WorkspaceLease::acquire(dir.path()).unwrap();
        note_bot_thread_asked(&lease, "bot", "thread", 20, "Persist this.").unwrap();
        let turn = json!({ "input": 12, "output": 5, "cachedInput": 2, "costUsd": 0.01, "billing": "subscription" });
        note_bot_thread_usage(&lease, "bot", "thread", &turn, Some(12)).unwrap();
        let (_, task) =
            super::super::inline::read_turn_records(lease.directory(), "bot", "thread").unwrap();
        assert_eq!(
            task.to_string(),
            r#"{"threadId":"thread","title":"Persist this.","createdAt":1,"updatedAt":20,"resumeCursors":{},"unread":false,"lastThreadOrderAt":20,"titleFromFirstMessage":true,"titleMode":"automatic","askedAt":20,"usage":{"input":12,"output":5,"cachedInput":2,"costUsd":0.01,"billing":"subscription","turns":1,"lastTurn":{"input":12,"output":5,"cachedInput":2,"costUsd":0.01},"context":{"tokens":12,"window":200000}},"lastContextModel":"claude:claude-opus-5"}"#
        );
        note_bot_thread_usage(&lease, "bot", "thread", &turn, None).unwrap();
        let (_, task) =
            super::super::inline::read_turn_records(lease.directory(), "bot", "thread").unwrap();
        assert_eq!(task["usage"]["input"], 24);
        assert_eq!(task["usage"]["turns"], 2);
        assert_eq!(task["usage"]["cachedInput"], 4);
        assert_eq!(task["usage"]["billing"], "subscription");
        assert_eq!(
            task["usage"]["context"],
            json!({"tokens": 12, "window": 200000})
        );
        assert!(task.get("lastContextModel").is_none());
        for (cost, billing) in [(None, "subscription"), (Some(0.01), "mixed")] {
            let turn = json!({ "input": 1, "output": 1, "costUsd": cost, "billing": "metered" });
            note_bot_thread_usage(&lease, "bot", "thread", &turn, None).unwrap();
            let (_, task) =
                super::super::inline::read_turn_records(lease.directory(), "bot", "thread")
                    .unwrap();
            assert_eq!(task["usage"]["billing"], billing);
        }
    }

    #[test]
    fn a_turn_with_no_session_takes_the_conversation_from_the_engine_that_had_one() {
        let dir = tempfile::tempdir().unwrap();
        let task = json!({"threadId": "thread", "resumeCursors": {"codex": "held"}, "lastInstanceId": "codex"});
        let roster = json!([{"id": "bot", "threadId": "thread", "tasks": [task]}]);
        std::fs::write(dir.path().join("bots.json"), roster.to_string()).unwrap();
        std::fs::write(dir.path().join("data-format.json"), r#"{"format":2}"#).unwrap();
        let lease = WorkspaceLease::acquire(dir.path()).unwrap();
        note_bot_turn_dispatched(&lease, "bot", "thread", "grok", false).unwrap();
        let (_, task) =
            super::super::inline::read_turn_records(lease.directory(), "bot", "thread").unwrap();
        assert_eq!(task["lastInstanceId"], "grok");
        assert_eq!(task["resumeCursors"], json!({"codex": "held"}));
    }

    #[test]
    fn confirmed_rewind_replaces_cursors_in_the_task_and_selected_bot() {
        let dir = tempfile::tempdir().unwrap();
        let seed = node(dir.path(), "seed", "");
        let bot = seed["bot"].as_str().unwrap();
        let thread = seed["active"].as_str().unwrap();
        let lease = WorkspaceLease::acquire(dir.path()).unwrap();
        save_bot_resume_cursor(&lease, bot, thread, "other", "old").unwrap();
        update_bot_turn_record(
            &lease,
            bot,
            thread,
            |_| {},
            |task, replacement| {
                task["rewound"] = json!(true);
                replacement["rewound"] = json!(true);
                Ok(true)
            },
        )
        .unwrap();
        assert!(confirm_bot_turn_cursor(&lease, bot, thread, "claude", "stale", false).is_err());
        let (_, task) = read_bot_turn_records(&lease, bot, thread).unwrap();
        assert!(task.rewound);
        assert_eq!(task.resume_cursors["other"], "old");
        confirm_bot_turn_cursor(&lease, bot, thread, "claude", "fresh", true).unwrap();
        drop(lease);
        let reopened = node(dir.path(), "inspect-bot-roster", "");
        let bot = &reopened["bots"][0];
        let task = bot["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["threadId"] == thread)
            .unwrap();
        assert_eq!(task["rewound"], false);
        assert_eq!(bot["rewound"], false);
        assert_eq!(task["resumeCursors"], json!({"claude": "fresh"}));
        assert_eq!(bot["resumeCursors"], task["resumeCursors"]);
    }

    #[test]
    fn node_reads_rust_resume_cursors_with_selected_thread_mirror() {
        let dir = tempfile::tempdir().unwrap();
        let seed = node(dir.path(), "seed", "");
        let bot = seed["bot"].as_str().unwrap();
        let active = seed["active"].as_str().unwrap();
        let inactive = seed["firstTask"].as_str().unwrap();
        let lease = WorkspaceLease::acquire(dir.path()).unwrap();
        save_bot_resume_cursor(&lease, bot, active, "other", "other-session").unwrap();
        save_bot_resume_cursor(&lease, bot, active, "claude", "active-session").unwrap();
        save_bot_resume_cursor(&lease, bot, inactive, "claude", "inactive-session").unwrap();
        assert_eq!(
            pin_bot_turn_folder(&lease, bot, active, "/unused-private-folder", false).unwrap(),
            (None, false)
        );
        let (_, selected) = read_bot_turn_records(&lease, bot, active).unwrap();
        let (_, background) = read_bot_turn_records(&lease, bot, inactive).unwrap();
        assert_eq!(selected.cwd, Some(Value::Null));
        assert_eq!(selected.resume_cursors["claude"], "active-session");
        assert_eq!(background.resume_cursors["claude"], "inactive-session");
        assert_eq!(
            read_bot_turn_records(&lease, bot, "missing-thread")
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        let before = roster(dir.path()).unwrap();
        save_bot_resume_cursor(&lease, bot, inactive, "claude", "inactive-session").unwrap();
        assert_eq!(roster(dir.path()).unwrap(), before);
        drop(lease);

        let reopened = node(dir.path(), "inspect-bot-roster", "");
        let record = &reopened["bots"][0];
        assert_eq!(
            record["resumeCursors"],
            json!({
                "other": "other-session", "claude": "active-session",
            })
        );
        let tasks = record["tasks"].as_array().unwrap();
        let task = |thread: &str| {
            tasks
                .iter()
                .find(|task| task["threadId"] == thread)
                .unwrap()
        };
        assert_eq!(task(active).get("cwd"), Some(&Value::Null));
        assert_eq!(task(active)["resumeCursors"], record["resumeCursors"]);
        assert_eq!(
            task(inactive)["resumeCursors"]["claude"],
            "inactive-session"
        );
    }

    #[test]
    fn node_reads_folder_move_with_only_the_moved_thread_cursors_cleared() {
        for missing_folder in [false, true] {
            check_node_folder_move(missing_folder);
        }
    }

    fn check_node_folder_move(missing_folder: bool) {
        let dir = tempfile::tempdir().unwrap();
        let seed = node(dir.path(), "seed", "");
        let bot = seed["bot"].as_str().unwrap();
        let active = seed["active"].as_str().unwrap();
        let inactive = seed["firstTask"].as_str().unwrap();
        let lease = WorkspaceLease::acquire(dir.path()).unwrap();
        let private = if missing_folder {
            dir.path().join("deleted-project")
        } else {
            dir.path().join("task-workspaces").join(bot).join(active)
        };
        if !missing_folder {
            std::fs::create_dir_all(&private).unwrap();
        }
        let private = private.to_str().unwrap();
        let destination = dir.path().to_str().unwrap();
        assert_eq!(
            pin_bot_turn_folder(&lease, bot, active, private, true).unwrap(),
            (Some(private.to_owned()), false)
        );
        save_bot_resume_cursor(&lease, bot, active, "claude", "active-session").unwrap();
        save_bot_resume_cursor(&lease, bot, inactive, "claude", "inactive-session").unwrap();
        update_bot_turn_record(
            &lease,
            bot,
            active,
            |_| {},
            |_, record| {
                record["cwd"] = json!(destination);
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(
            pin_bot_turn_folder(&lease, bot, active, private, false).unwrap(),
            (Some(destination.to_owned()), true)
        );
        drop(lease);

        let reopened = node(dir.path(), "inspect-bot-roster", "");
        let record = &reopened["bots"][0];
        let tasks = record["tasks"].as_array().unwrap();
        let task = |thread: &str| {
            tasks
                .iter()
                .find(|task| task["threadId"] == thread)
                .unwrap()
        };
        assert_eq!(task(active)["cwd"], destination);
        assert_eq!(task(active)["resumeCursors"], json!({}));
        assert_eq!(record["resumeCursors"], json!({}));
        assert_eq!(
            task(inactive)["resumeCursors"],
            json!({ "claude": "inactive-session" })
        );
    }

    #[test]
    fn node_reads_the_batch_and_continues_writing_the_new_bot() {
        let dir = tempfile::tempdir().unwrap();
        let seed = node(dir.path(), "seed", "");
        let original = roster(dir.path()).unwrap();
        let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
        let bots = add_personal_bots(&mut lease, &[DRAFT, DRAFT], &MODEL, Ok).unwrap();
        assert_eq!(
            bots.iter().map(|bot| bot.name.as_str()).collect::<Vec<_>>(),
            ["Rollback bot 2", "Rollback bot 3"]
        );
        assert_ne!(bots[0].id, bots[1].id);
        assert_ne!(bots[0].thread_id, bots[1].thread_id);
        let current = roster(dir.path()).unwrap();
        let old_records: Vec<&RawValue> = serde_json::from_str(&original).unwrap();
        let new_records: Vec<&RawValue> = serde_json::from_str(&current).unwrap();
        assert_eq!(new_records[2].get(), old_records[0].get());
        drop(lease);

        let reopened = node(dir.path(), "inspect-bot-roster", "Rollback bot 2");
        let imported = &reopened["bots"][1];
        assert_eq!(reopened["bots"][2]["id"], seed["bot"]);
        assert_eq!(imported["threadId"], bots[0].thread_id.to_string());
        assert_eq!(imported["name"], bots[0].name);
        assert_eq!(imported["composio"], false);
        assert_eq!(imported["connectorTools"], json!({}));
        assert_eq!(imported["mcpServers"], json!([]));
        assert_eq!(imported["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(imported["tasks"][0]["approvalMode"], "ask");
        assert_eq!(imported["tasks"][0]["alwaysAllow"], json!([]));
        assert_eq!(reopened["undo"], Value::Null);
        assert_eq!(reopened["resumed"]["title"], "Node after bot append");
        let reopened = node(dir.path(), "inspect-bot-roster", "");
        assert_eq!(reopened["bots"][1]["tasks"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn node_resolves_both_crash_points_from_rust() {
        for (crash_at, accepted) in [("rows", false), ("roster", true)] {
            let dir = tempfile::tempdir().unwrap();
            node(dir.path(), "seed", "");
            crash(dir.path(), crash_at, "personal");

            let db = Connection::open(dir.path().join("registry.db")).unwrap();
            assert!(meta(&db, "undo").unwrap().is_some());
            let count = || {
                db.query_row("SELECT COUNT(*) FROM threads", [], |r| r.get::<_, u64>(0))
                    .unwrap()
            };
            let pending = count();
            let reopened = node(dir.path(), "inspect-bot-roster", "");
            assert_eq!(
                reopened["bots"].as_array().unwrap().len(),
                if accepted { 2 } else { 1 }
            );
            assert_eq!(count(), pending - u64::from(!accepted));
            assert_eq!(meta(&db, "undo").unwrap(), None);
            assert!(
                history_for(&db, Roster::Bots)
                    .unwrap()
                    .iter()
                    .all(|entry| matches!(entry.state, HashState::Accepted))
            );
            assert_eq!(
                reopened["marker"]["generation"],
                reopened["databaseGeneration"]
            );
        }
    }

    #[test]
    fn rust_can_resume_each_commit_point_and_refuses_a_diverged_roster() {
        for (crash_at, accepted) in [("rows", false), ("roster", true)] {
            let dir = tempfile::tempdir().unwrap();
            node(dir.path(), "seed", "");
            crash(dir.path(), crash_at, "personal");
            let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
            let actual = fs::read(dir.path().join(FILE)).unwrap();
            fs::write(dir.path().join(FILE), "[]").unwrap();
            assert_eq!(
                recover_pending_bot_append(&mut lease).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            let db = Connection::open(dir.path().join("registry.db")).unwrap();
            assert!(meta(&db, "undo").unwrap().is_some());
            fs::write(dir.path().join(FILE), actual).unwrap();
            recover_pending_bot_append(&mut lease).unwrap();
            recover_pending_bot_append(&mut lease).unwrap();
            validate_task_workspace(&lease).unwrap();
            let bots =
                crate::registry::read_leased_part(&lease, crate::registry::Part::Bots).unwrap();
            assert_eq!(bots.as_array().unwrap().len(), if accepted { 2 } else { 1 });
            assert_eq!(meta(&db, "undo").unwrap(), None);
            let rows: usize = db
                .query_row("SELECT COUNT(*) FROM threads", [], |row| row.get(0))
                .unwrap();
            let represented: usize = bots
                .as_array()
                .unwrap()
                .iter()
                .map(|bot| bot["tasks"].as_array().unwrap().len())
                .sum();
            assert_eq!(rows, represented);
        }
    }

    #[test]
    fn either_backend_recovers_interrupted_resume_cursor_write() {
        for reader in ["node", "rust"] {
            for (at, accepted) in [("rows", false), ("roster", true)] {
                let dir = tempfile::tempdir().unwrap();
                let seed = node(dir.path(), "seed", "");
                crash(dir.path(), at, "resume-cursor");
                let db = Connection::open(dir.path().join("registry.db")).unwrap();
                assert!(meta(&db, "undo").unwrap().is_some());
                let bot = if reader == "node" {
                    node(dir.path(), "inspect-bot-roster", "")["bots"][0].clone()
                } else {
                    let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
                    recover_pending_bot_append(&mut lease).unwrap();
                    validate_task_workspace(&lease).unwrap();
                    crate::registry::read_leased_part(&lease, crate::registry::Part::Bots).unwrap()
                        [0]
                    .clone()
                };
                let raw: Value = serde_json::from_str(&roster(dir.path()).unwrap()).unwrap();
                let task = bot["tasks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|task| task["threadId"] == seed["active"])
                    .unwrap();
                for owner in [&raw[0], task] {
                    assert_eq!(
                        owner["resumeCursors"]["crash-instance"].as_str(),
                        accepted.then_some("crash-session"),
                    );
                }
                assert_eq!(meta(&db, "undo").unwrap(), None);
            }
        }
    }

    #[test]
    fn either_backend_recovers_interrupted_selection_without_losing_threads() {
        for reader in ["node", "rust"] {
            for (at, accepted) in [("rows", false), ("roster", true)] {
                let dir = tempfile::tempdir().unwrap();
                let seed = node(dir.path(), "seed", "");
                crash(dir.path(), at, "select");
                let db = Connection::open(dir.path().join("registry.db")).unwrap();
                assert!(meta(&db, "undo").unwrap().is_some());
                let bot = if reader == "node" {
                    node(dir.path(), "inspect-bot-roster", "")["bots"][0].clone()
                } else {
                    let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
                    recover_pending_bot_append(&mut lease).unwrap();
                    validate_task_workspace(&lease).unwrap();
                    crate::registry::read_leased_part(&lease, crate::registry::Part::Bots).unwrap()
                        [0]
                    .clone()
                };
                assert_eq!(
                    bot["threadId"],
                    seed[if accepted { "firstTask" } else { "active" }]
                );
                assert_eq!(bot["tasks"].as_array().unwrap().len(), 2);
                assert_eq!(meta(&db, "undo").unwrap(), None);
            }
        }
    }

    #[test]
    fn either_backend_recovers_interrupted_archive_and_replacement_main_together() {
        for reader in ["node", "rust"] {
            for (at, accepted) in [("rows", false), ("roster", true)] {
                let dir = tempfile::tempdir().unwrap();
                let seed = node(dir.path(), "seed-switched", &Uuid::new_v4().to_string());
                let records: Value = serde_json::from_str(&roster(dir.path()).unwrap()).unwrap();
                let old_main = records[0]["mainThreadKept"]["id"].clone();
                assert_ne!(old_main, seed["firstTask"]);
                crash(dir.path(), at, "archive");
                let db = Connection::open(dir.path().join("registry.db")).unwrap();
                assert!(meta(&db, "undo").unwrap().is_some());

                let bot = if reader == "node" {
                    node(dir.path(), "inspect-bot-roster", "")["bots"][0].clone()
                } else {
                    let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
                    recover_pending_bot_append(&mut lease).unwrap();
                    validate_task_workspace(&lease).unwrap();
                    crate::registry::read_leased_part(&lease, crate::registry::Part::Bots).unwrap()
                        [0]
                    .clone()
                };
                let main = if accepted {
                    &seed["firstTask"]
                } else {
                    &old_main
                };
                assert_eq!(&bot["mainThreadKept"]["id"], main);
                assert_eq!(bot["threadId"], seed["active"]);
                let tasks = bot["tasks"].as_array().unwrap();
                assert_eq!(tasks.len(), 3);
                let old = tasks
                    .iter()
                    .find(|task| task["threadId"] == old_main)
                    .unwrap();
                assert_eq!(old.get("archivedAt"), accepted.then_some(&json!(0)));
                assert_eq!(old.get("pinned"), accepted.then_some(&json!(true)));
                assert_eq!(meta(&db, "undo").unwrap(), None);
            }
        }
    }

    #[test]
    fn a_rejected_row_or_result_leaves_the_roster_and_database_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let seed = node(dir.path(), "seed", "");
        let former = roster(dir.path()).unwrap();
        let marker = fs::read(dir.path().join(GENERATION)).unwrap();
        let db = Connection::open(dir.path().join("registry.db")).unwrap();
        let before = db
            .query_row("SELECT COUNT(*) FROM threads", [], |row| {
                row.get::<_, u64>(0)
            })
            .unwrap();
        db.execute_batch(&format!(
            "CREATE TRIGGER reject_second_bot_row BEFORE INSERT ON threads
             WHEN (SELECT COUNT(*) FROM threads) > {before}
             BEGIN SELECT RAISE(ABORT, 'fixture second row refused'); END;"
        ))
        .unwrap();
        let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
        let error = add_personal_bots(&mut lease, &[DRAFT, DRAFT], &MODEL, Ok)
            .err()
            .unwrap();
        assert!(error.to_string().contains("fixture second row refused"));
        db.execute_batch("DROP TRIGGER reject_second_bot_row;")
            .unwrap();
        let error = add_personal_bots(&mut lease, &[DRAFT], &MODEL, |_| {
            Err::<(), _>(invalid("fixture could not prepare the bot"))
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "fixture could not prepare the bot");
        assert_eq!(roster(dir.path()).unwrap(), former);
        assert_eq!(fs::read(dir.path().join(GENERATION)).unwrap(), marker);
        assert_eq!(meta(&db, "undo").unwrap(), None);
        assert_eq!(
            meta(&db, "generation").unwrap().unwrap(),
            seed["databaseGeneration"].to_string()
        );
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM threads", [], |row| row
                .get::<_, u64>(0))
                .unwrap(),
            before
        );
    }

    #[test]
    fn both_readers_settle_the_department_with_its_roster() {
        for (crash_at, accepted) in [("rows", false), ("roster", true), ("department", true)] {
            for reopen_in_rust in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                node(dir.path(), "seed", "");
                crash(dir.path(), crash_at, "department");
                if reopen_in_rust {
                    let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
                    recover_pending_bot_append(&mut lease).unwrap();
                    recover_pending_bot_append(&mut lease).unwrap();
                    assert_eq!(
                        department_names(&lease).unwrap(),
                        if accepted {
                            vec!["Imported department"]
                        } else {
                            vec![]
                        }
                    );
                }
                let reopened = node(dir.path(), "inspect-bot-roster", "");
                assert_eq!(reopened["undo"], Value::Null);
                if accepted {
                    assert_eq!(reopened["sections"], json!(["Imported department"]));
                    assert_eq!(reopened["bots"][0]["section"], "Imported department");
                    assert_eq!(reopened["bots"][1]["section"], "Imported department");
                    assert_eq!(reopened["bots"].as_array().unwrap().len(), 3);
                } else {
                    assert_eq!(reopened["sections"], json!([]));
                    assert_eq!(reopened["bots"].as_array().unwrap().len(), 1);
                }
            }
        }
    }

    #[test]
    fn both_readers_settle_rooms_and_bots_as_one_import() {
        for (phase, committed) in [
            ("rows", false),
            ("roster", false),
            ("rooms", true),
            ("department", true),
        ] {
            for open_in_rust in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                node(dir.path(), "seed", "");
                let bot_path = dir.path().join("bots.json");
                let before = fs::read(&bot_path).unwrap();
                crash(dir.path(), phase, "rooms");
                if open_in_rust {
                    let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
                    recover_pending_bot_append(&mut lease).unwrap();
                    recover_pending_bot_append(&mut lease).unwrap();
                }
                let reopened = node(dir.path(), "inspect-room-roster", "");
                assert_eq!(reopened["undo"], Value::Null, "{phase} rust={open_in_rust}");
                let db = Connection::open(dir.path().join("registry.db")).unwrap();
                let group_rows = db
                    .query_row(
                        "SELECT COUNT(*) FROM threads WHERE owner_kind = 'group'",
                        [],
                        |row| row.get::<_, u64>(0),
                    )
                    .unwrap();
                assert_eq!(
                    group_rows,
                    u64::from(committed),
                    "{phase} rust={open_in_rust}"
                );
                if committed {
                    assert_eq!(reopened["botCount"], 3);
                    assert_eq!(reopened["sections"], json!(["Imported department"]));
                    assert_eq!(reopened["groups"][0]["name"], "Room");
                    assert_eq!(reopened["groups"][0]["tasks"][0]["title"], "New task");
                } else {
                    assert_eq!(reopened["botCount"], 1);
                    assert_eq!(reopened["sections"], json!([]));
                    assert_eq!(reopened["groups"], json!([]));
                    assert_eq!(fs::read(&bot_path).unwrap(), before);
                }
            }
        }
    }

    #[test]
    fn either_reader_recovers_selected_ask_task_and_roster_together() {
        for (phase, published) in [("rows", false), ("roster", true)] {
            for rust_first in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let seed = node(dir.path(), "seed-switched", "seeded-task-0123456789");
                crash(dir.path(), phase, "selected-ask");
                let db = Connection::open(dir.path().join("registry.db")).unwrap();
                assert!(meta(&db, "undo").unwrap().is_some());
                if rust_first {
                    let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
                    recover_pending_bot_append(&mut lease).unwrap();
                    recover_pending_bot_append(&mut lease).unwrap();
                }
                let reopened = node(dir.path(), "inspect-bot-roster", "Fixture Starter");
                assert_eq!(reopened["undo"], Value::Null);
                let bot = &reopened["bots"][0];
                let found = bot["tasks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|task| task["title"] == "Selected after crash");
                if published {
                    let task = found.expect("published task is durable");
                    assert_eq!(bot["threadId"], task["threadId"]);
                    assert_eq!(bot["resumeCursors"], json!({}));
                    assert_eq!(reopened["messages"], json!([]));
                } else {
                    assert!(found.is_none());
                    assert_eq!(bot["threadId"], seed["active"]);
                    assert_eq!(reopened["messages"][0]["text"], "Already selected in Node");
                }
            }
        }
    }

    #[test]
    fn either_reader_settles_interrupted_room_task_and_selection_together() {
        for (phase, published) in [("rows", false), ("roster", true)] {
            for rust_first in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                node(dir.path(), "seed", "");
                let original = {
                    let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
                    add_team(
                        &mut lease,
                        TeamBatch {
                            brief: None,
                            department: "Imported department",
                            bots: &[DRAFT, DRAFT],
                            rooms: &[RoomDraft {
                                name: "Room".into(),
                                member_indexes: vec![0, 1],
                                bulletin: "A shared room".into(),
                                responder: RoomResponder::Member(0),
                            }],
                            leader: None,
                        },
                        &MODEL,
                        |_, _, rooms| Ok(rooms[0]["threadId"].clone()),
                    )
                    .unwrap()
                };
                crash(dir.path(), phase, "room-task");
                let db = Connection::open(dir.path().join("registry.db")).unwrap();
                assert!(meta(&db, "undo").unwrap().is_some());
                if rust_first {
                    let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
                    recover_pending_bot_append(&mut lease).unwrap();
                    recover_pending_bot_append(&mut lease).unwrap();
                }
                let reopened = node(dir.path(), "inspect-room-roster", "");
                let room = &reopened["groups"][0];
                assert_eq!(reopened["undo"], Value::Null);
                let tasks = room["tasks"].as_array().unwrap();
                assert_eq!(tasks.len(), 1 + usize::from(published));
                assert_eq!(room["threadId"], tasks[0]["threadId"]);
                assert_eq!(tasks.last().unwrap()["threadId"], original);
                if published {
                    assert_eq!(tasks[0]["title"], "After crash");
                }
            }
        }
    }

    #[test]
    fn room_switch_recovers_selection_and_read_cursor_together_in_both_backends() {
        for (phase, published) in [("rows", false), ("roster", true)] {
            for rust_first in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let seed = node(dir.path(), "seed-room-switch", "test-room-switch-key");
                let fixture = &seed["roomSwitch"];
                crash(dir.path(), phase, "room-switch");
                let db = Connection::open(dir.path().join("registry.db")).unwrap();
                assert!(meta(&db, "undo").unwrap().is_some());
                if rust_first {
                    let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
                    recover_pending_bot_append(&mut lease).unwrap();
                }
                let reopened = node(dir.path(), "inspect-room-roster", "");
                let room = reopened["groups"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|room| room["id"] == fixture["room"])
                    .unwrap();
                let task = room["tasks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|task| task["threadId"] == fixture["saved"])
                    .unwrap();
                assert_eq!(reopened["undo"], Value::Null);
                assert_eq!(
                    room["threadId"],
                    fixture[if published { "saved" } else { "original" }]
                );
                assert_eq!(task["unread"], !published);
                if published {
                    assert_eq!(task["lastReadMessageId"], fixture["leaf"]);
                    assert_eq!(room["lastReadMessageId"], fixture["leaf"]);
                } else {
                    assert!(task.get("lastReadMessageId").is_none());
                }
            }
        }
    }

    fn crash(dir: &Path, crash_at: &str, mode: &str) {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "registry::write::bots::tests::crash_bot_append",
            ])
            .env("OMB_BOT_APPEND_FIXTURE", dir)
            .env("OMB_BOT_APPEND_CRASH_AT", crash_at)
            .env("OMB_BOT_APPEND_MODE", mode)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    #[ignore = "fixture subprocess"]
    fn crash_bot_append() {
        let path = std::env::var_os("OMB_BOT_APPEND_FIXTURE").unwrap();
        let stop_after = match std::env::var("OMB_BOT_APPEND_CRASH_AT").as_deref() {
            Ok("rows") => Phase::RowsCommitted,
            Ok("roster") => Phase::RosterPublished,
            Ok("rooms") => Phase::RoomsPublished,
            Ok("department") => Phase::DepartmentRegistered,
            _ => panic!("invalid crash point"),
        };
        let mut lease = WorkspaceLease::acquire(Path::new(&path)).unwrap();
        let checkpoint = |phase| {
            if phase == stop_after {
                std::process::exit(0);
            }
        };
        if std::env::var("OMB_BOT_APPEND_MODE").as_deref() == Ok("selected-ask") {
            let bots =
                crate::registry::read_leased_part(&lease, crate::registry::Part::Bots).unwrap();
            let bot = &bots[0];
            super::super::create_desktop_task_checkpoint(
                &mut lease,
                bot["id"].as_str().unwrap(),
                "Selected after crash",
                None,
                Some(bot["mainThreadKept"]["id"].as_str().unwrap()),
                super::super::TaskApproval::ask(),
                (super::super::TaskOptions::default(), |_| Ok(())),
                checkpoint,
            )
            .unwrap();
            panic!("the process did not exit at the requested fault point");
        }
        if std::env::var("OMB_BOT_APPEND_MODE").as_deref() == Ok("resume-cursor") {
            let bots =
                crate::registry::read_leased_part(&lease, crate::registry::Part::Bots).unwrap();
            let bot = &bots[0];
            save_resume_cursor(
                &lease,
                bot["id"].as_str().unwrap(),
                bot["threadId"].as_str().unwrap(),
                "crash-instance",
                Some("crash-session"),
                None,
                checkpoint,
            )
            .unwrap();
            panic!("the process did not exit at the requested fault point");
        }
        if std::env::var("OMB_BOT_APPEND_MODE").as_deref() == Ok("select") {
            let bots =
                crate::registry::read_leased_part(&lease, crate::registry::Part::Bots).unwrap();
            let bot = &bots[0];
            let active = bot["threadId"].as_str().unwrap();
            let thread = bot["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find_map(|task| task["threadId"].as_str().filter(|id| *id != active))
                .unwrap();
            select_thread(
                &lease,
                bot["id"].as_str().unwrap(),
                thread,
                active,
                checkpoint,
            )
            .unwrap();
            panic!("the process did not exit at the requested fault point");
        }
        if std::env::var("OMB_BOT_APPEND_MODE").as_deref() == Ok("archive") {
            use crate::registry::{BotThreadMetadata, ThreadArchive, ThreadTimestamp};
            let records: Value = serde_json::from_str(&roster(lease.directory()).unwrap()).unwrap();
            let bot = &records[0];
            let old = bot["mainThreadKept"]["id"].as_str().unwrap();
            let active = bot["threadId"].as_str().unwrap();
            let rows =
                crate::registry::read_leased_part(&lease, crate::registry::Part::Bots).unwrap();
            let first = rows[0]["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find_map(|task| {
                    task["threadId"]
                        .as_str()
                        .filter(|id| *id != old && *id != active)
                })
                .unwrap();
            let edit = BotThreadMetadata::new(None, Some(true))
                .unwrap()
                .with_archive(ThreadArchive::Archived(
                    ThreadTimestamp::new(0.into()).unwrap(),
                ));
            save_metadata_and_main(
                &lease,
                bot["id"].as_str().unwrap(),
                old,
                &edit,
                first,
                checkpoint,
            )
            .unwrap();
            panic!("the process did not exit at the requested fault point");
        }
        if std::env::var("OMB_BOT_APPEND_MODE").as_deref() == Ok("room-task") {
            let rooms =
                crate::registry::read_leased_part(&lease, crate::registry::Part::Rooms).unwrap();
            create_room_task_with_checkpoint(
                &lease,
                rooms[0]["id"].as_str().unwrap(),
                "After crash",
                true,
                None,
                None,
                checkpoint,
            )
            .unwrap();
            panic!("the process did not exit at the requested fault point");
        }
        if std::env::var("OMB_BOT_APPEND_MODE").as_deref() == Ok("room-switch") {
            let rooms =
                crate::registry::read_leased_part(&lease, crate::registry::Part::Rooms).unwrap();
            let room = rooms
                .as_array()
                .unwrap()
                .iter()
                .find(|room| room["name"] == "Fixture room")
                .unwrap();
            let task = room["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|task| task["title"] == "Saved room thread")
                .unwrap();
            let thread = task["threadId"].as_str().unwrap();
            let db = Connection::open(lease.directory().join("messages.db")).unwrap();
            let leaf: String = db
                .query_row(
                    "SELECT active_leaf_id FROM thread_state WHERE thread_id = ?1",
                    [thread],
                    |row| row.get(0),
                )
                .unwrap();
            select_room_task_at(
                &lease,
                room["id"].as_str().unwrap(),
                thread,
                Some(&leaf),
                checkpoint,
            )
            .unwrap();
            panic!("the process did not exit at the requested fault point");
        }
        let rooms = [RoomDraft {
            name: "Room".into(),
            member_indexes: vec![0, 1],
            bulletin: "A shared room".into(),
            responder: RoomResponder::Member(0),
        }];
        let drafts = [DRAFT, DRAFT];
        let team = TeamBatch {
            department: "Imported department",
            brief: None,
            bots: &drafts,
            rooms: &[],
            leader: None,
        };
        let department = match std::env::var("OMB_BOT_APPEND_MODE").as_deref() {
            Ok("personal") => None,
            Ok("department") => Some(team),
            Ok("rooms") => Some(TeamBatch {
                rooms: &rooms,
                leader: Some(0),
                ..team
            }),
            _ => panic!("invalid append mode"),
        };
        append(
            &mut lease,
            &drafts[..if department.is_some() { 2 } else { 1 }],
            &MODEL,
            department.as_ref(),
            |_, bots, _| Ok(bots),
            checkpoint,
        )
        .unwrap();
        panic!("the process did not exit at the requested fault point");
    }

    #[test]
    fn batch_guards_reject_bad_drafts_models_and_teams() {
        let dir = tempfile::tempdir().unwrap();
        let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();

        assert!(add_personal_bots(&mut lease, &[], &MODEL, Ok).is_err());
        let blank_model = ModelChoice {
            instance_id: " ",
            model: MODEL.model,
        };
        assert!(add_personal_bots(&mut lease, &[DRAFT], &blank_model, Ok).is_err());
        let bad_color = BotDraft {
            color: "mauve",
            ..DRAFT
        };
        assert!(add_personal_bots(&mut lease, &[bad_color], &MODEL, Ok).is_err());
        let bad_name = BotDraft {
            name: "two\nlines",
            ..DRAFT
        };
        assert!(add_personal_bots(&mut lease, &[bad_name], &MODEL, Ok).is_err());
        let soul = "x".repeat(24_001);
        let long_soul = BotDraft {
            soul: &soul,
            ..DRAFT
        };
        assert!(add_personal_bots(&mut lease, &[long_soul], &MODEL, Ok).is_err());
        let many: Vec<_> = (0..=MAX_BATCH).map(|_| DRAFT).collect();
        assert!(add_personal_bots(&mut lease, &many, &MODEL, Ok).is_err());
        drop(lease);

        let dir = tempfile::tempdir().unwrap();
        node(dir.path(), "seed", "");
        let mut lease = WorkspaceLease::acquire(dir.path()).unwrap();
        let drafts = [DRAFT];
        let no_rooms: [RoomDraft; 0] = [];
        assert!(
            add_team(
                &mut lease,
                TeamBatch {
                    brief: None,
                    department: " ",
                    bots: &drafts,
                    rooms: &no_rooms,
                    leader: None,
                },
                &MODEL,
                |_, bots, _| Ok(bots),
            )
            .is_err()
        );
        assert!(
            add_team(
                &mut lease,
                TeamBatch {
                    brief: None,
                    department: "Dept",
                    bots: &drafts,
                    rooms: &no_rooms,
                    leader: Some(1),
                },
                &MODEL,
                |_, bots, _| Ok(bots),
            )
            .is_err()
        );
        let bad_room = [RoomDraft {
            name: "Room".into(),
            member_indexes: vec![0, 0],
            bulletin: String::new(),
            responder: RoomResponder::Mentions,
        }];
        assert!(
            add_team(
                &mut lease,
                TeamBatch {
                    brief: None,
                    department: "Dept",
                    bots: &drafts,
                    rooms: &bad_room,
                    leader: None,
                },
                &MODEL,
                |_, bots, _| Ok(bots),
            )
            .is_err()
        );
        let ghost_responder = [RoomDraft {
            name: "Room".into(),
            member_indexes: vec![0],
            bulletin: String::new(),
            responder: RoomResponder::Member(1),
        }];
        assert!(
            add_team(
                &mut lease,
                TeamBatch {
                    brief: None,
                    department: "Dept",
                    bots: &drafts,
                    rooms: &ghost_responder,
                    leader: None,
                },
                &MODEL,
                |_, bots, _| Ok(bots),
            )
            .is_err()
        );
    }

    #[test]
    fn validator_edges_match_the_batch_rules() {
        assert!(valid(&DRAFT));
        let long_expression = "x".repeat(81);
        let expression = BotDraft {
            mascot_expression: Some(&long_expression),
            ..DRAFT
        };
        assert!(!valid(&expression));
        let long_body = "x".repeat(41);
        let body = BotDraft {
            mascot_body: Some(&long_body),
            ..DRAFT
        };
        assert!(!valid(&body));
        let room = |members: Vec<usize>, bulletin: String| RoomDraft {
            name: "Room".into(),
            member_indexes: members,
            bulletin,
            responder: RoomResponder::Auto(Some(1)),
        };
        assert!(!valid_room(&room(vec![0, 1], "x".repeat(12_001)), 2));
        assert!(valid_room(&room(vec![0, 1], String::new()), 2));
        assert!(!valid_room(&room(vec![], String::new()), 2));
    }
}
