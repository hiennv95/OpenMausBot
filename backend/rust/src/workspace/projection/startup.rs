use super::departments::Departments;
use super::js::{js_trim, truthy, utf16_len};
use super::{counts_as_unread, group_snapshot_page, owns_thread, unsupported, visible_task_title};
use crate::workspace::history::{Anchor, History, Newest, Page};
use crate::workspace::{Fixture, MESSAGE_PAGE_MAX, SNAPSHOT_TAIL};
use omb_backend::thread_link::ThreadLink;
use serde_json::{Map, Number, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{self, BufRead, BufReader};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

type Record = Map<String, Value>;

const APPROVAL_MODES: [&str; 5] = ["ask", "edits", "auto", "full", "custom"];
const FULL_ACCESS_DEFAULT_SINCE: f64 = 1_791_936_000_000.0;
const TOOL_GRANT: &str = "provider-tool:";
const MAX_ALWAYS_ALLOW: usize = 200;
const RETIRED_APPS: [&str; 1] = ["highlevel"];
const BOT_PRIVATE: [&str; 11] = [
    "resumeCursors",
    "home",
    "mainThreadChoice",
    "mainThreadKept",
    "tasks",
    "avatarUrl",
    "approvalGrant",
    "lastProfileRequestId",
    "lastTeamSetupReceipt",
    "packageBase",
    "assignedSkills",
];
const TASK_PRIVATE: [&str; 8] = [
    "resumeCursors",
    "lastInstanceId",
    "handedMessages",
    "appliedCompactionId",
    "contextFloor",
    "lastContextModel",
    "surfaceSource",
    "askedAt",
];

struct Markers {
    legacy_work_repaired: bool,
    grants_recovered: bool,
    model_copies_cleared: bool,
    asked_at_filled: bool,
}

impl Markers {
    fn read(directory: &Path) -> io::Result<Self> {
        let marked = |name: &str| directory.join(name).try_exists();
        Ok(Self {
            legacy_work_repaired: marked("legacy-work-threads-follow-bot")?,
            grants_recovered: marked("always-allow-recovered")?,
            model_copies_cleared: marked("thread-model-copies-cleared")?,
            asked_at_filled: marked("asked-at-filled")?,
        })
    }
}

pub(super) fn project(
    directory: &Path,
    history: &History,
    bots: Vec<Value>,
    groups: Vec<Value>,
) -> io::Result<(Fixture, StoredBots)> {
    let mut bots = records(bots)?;
    let mut groups = records(groups)?;
    refuse_runtime_state(directory, &bots)?;
    let mut departments = Departments::read(directory)?;
    departments.register(
        bots.iter()
            .chain(&groups)
            .filter_map(|record| record.get("section")),
    )?;
    let markers = Markers::read(directory)?;
    if !markers.legacy_work_repaired {
        repair_legacy_work_threads(&mut bots)?;
    }
    for bot in &mut bots {
        normalize_bot(bot)?;
    }
    keep_one_chief_per_scope(&mut bots)?;
    for bot in &mut bots {
        bot.remove("peers");
        bot.remove("approvePeerComms");
    }
    if !markers.grants_recovered {
        recover_thread_grants(&mut bots)?;
    }
    let bot_ids: HashSet<String> = bots
        .iter()
        .map(|bot| text(bot, "id").map(str::to_owned))
        .collect::<io::Result<_>>()?;
    for group in &mut groups {
        normalize_group(group, &bot_ids)?;
    }
    for bot in &mut bots {
        settle_tasks(bot, !markers.model_copies_cleared)?;
    }
    for thread in known_threads(&bots, &groups)? {
        if history.has_legacy_transcript(&thread)? {
            return Err(unsupported(
                "a transcript Node migrates from its legacy file",
            ));
        }
    }
    repair_thread_times(history, &mut bots, &mut groups)?;
    if !markers.asked_at_filled {
        fill_asked_ats(history, &mut bots)?;
    }
    refuse_duplicate_pair_conversations(&bots)?;
    refuse_missing_default_bot(directory, &bots)?;
    refuse_room_usage(directory, &groups)?;

    let now = now();
    let mut unsaved_keeps = HashSet::new();
    let mut wired = Vec::with_capacity(bots.len());
    for bot in &mut bots {
        let (main, kept) = keep_main_thread(bot)?;
        if kept {
            unsaved_keeps.insert(text(bot, "id")?.to_owned());
        }
        wired.push(wire_bot(bot, main.as_deref(), history, now)?);
    }
    let queues = history.queued_chips(|owner, thread| owns_thread(&wired, owner, thread))?;
    let rooms = groups
        .iter()
        .map(|group| wire_group(group, &bots, history))
        .collect::<io::Result<Vec<_>>>()?;
    let computer_control: Record = wired
        .iter()
        .map(|bot| {
            (
                bot["id"].as_str().expect("bot id").to_owned(),
                json!({ "held": false, "helpReason": null }),
            )
        })
        .collect();
    let fixture = Fixture {
        epoch: uuid::Uuid::new_v4().simple().to_string(),
        snapshot: Map::from_iter([
            ("bots".into(), Value::Array(wired)),
            ("botQueuedMessages".into(), queues),
            ("sections".into(), json!(departments.sections)),
            ("departmentMeta".into(), departments.meta),
            ("groups".into(), Value::Array(rooms)),
            ("computerControl".into(), Value::Object(computer_control)),
            ("together".into(), json!({ "newBot": true })),
        ]),
    };
    Ok((
        fixture,
        StoredBots {
            bots,
            unsaved_keeps,
        },
    ))
}

/// The bots as Node holds them in memory once its store has loaded them: what a load changes in each bot, without the
/// conversations' own.
pub(in crate::workspace) fn loaded_bots(
    directory: &Path,
    bots: Vec<Value>,
) -> io::Result<Vec<Value>> {
    let mut bots = records(bots)?;
    let markers = Markers::read(directory)?;
    for bot in &mut bots {
        normalize_bot(bot)?;
    }
    keep_one_chief_per_scope(&mut bots)?;
    for bot in &mut bots {
        bot.remove("peers");
        bot.remove("approvePeerComms");
    }
    if !markers.grants_recovered {
        recover_thread_grants(&mut bots)?;
    }
    Ok(bots.into_iter().map(Value::Object).collect())
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as f64
}

pub(in crate::workspace) struct StoredBots {
    bots: Vec<Record>,
    unsaved_keeps: HashSet<String>,
}

pub(in crate::workspace) struct Reprojection {
    id: String,
    record: Record,
    pending: bool,
    keep: Option<String>,
    settings: Record,
}

impl Reprojection {
    pub(in crate::workspace) fn kept(&self) -> Option<&str> {
        self.keep.as_deref()
    }

    pub(in crate::workspace) fn task(&self, thread: &str) -> Value {
        let task = tasks(&self.record)
            .find(|task| task["threadId"] == thread)
            .expect("changed task");
        Value::Object(wire_task(task, &self.record["modelSelection"], now()))
    }
}

impl StoredBots {
    /// A room as open apps are told of it, from its record as Node holds it in memory.
    pub(in crate::workspace) fn wire_room(&self, room: &Record, page: Page) -> io::Result<Value> {
        wire_group_with(room, &self.bots, page)
    }

    /// The same for a server that does not keep its bots, from the bots as the folder holds them.
    pub(in crate::workspace) fn wire_room_among(
        bots: &[Value],
        room: &Record,
        page: Page,
    ) -> io::Result<Value> {
        let bots: Vec<Record> = bots
            .iter()
            .map(|bot| {
                bot.as_object()
                    .cloned()
                    .ok_or_else(|| unsupported("a bot that is not a record"))
            })
            .collect::<io::Result<_>>()?;
        wire_group_with(room, &bots, page)
    }

    pub(in crate::workspace) fn prepend(&mut self, record: Record) {
        self.bots.insert(0, record);
    }

    pub(in crate::workspace) fn prepend_task(&mut self, id: &str, task: Value) {
        let bot = self
            .bots
            .iter_mut()
            .find(|bot| bot["id"] == id)
            .expect("stored bot");
        bot["tasks"]
            .as_array_mut()
            .expect("stored tasks")
            .insert(0, task);
    }

    pub(in crate::workspace) fn suggest_link(&mut self, id: &str, thread: &str, link: &ThreadLink) {
        if let Some(bot) = self.bots.iter_mut().find(|bot| bot["id"] == id)
            && let Some(task) = tasks_mut(bot).find(|task| task["threadId"] == thread)
        {
            link.suggest(task);
        }
    }

    /// Fields the server's own bookkeeping put on a task (a null removes one), so a later edit of the task does not lose them.
    pub(in crate::workspace) fn set_task_fields(
        &mut self,
        id: &str,
        thread: &str,
        fields: &Record,
    ) {
        if let Some(bot) = self.bots.iter_mut().find(|bot| bot["id"] == id)
            && let Some(task) = tasks_mut(bot).find(|task| task["threadId"] == thread)
        {
            for (key, value) in fields {
                if value.is_null() {
                    task.shift_remove(key);
                } else {
                    task.insert(key.clone(), value.clone());
                }
            }
        }
    }

    pub(in crate::workspace) fn apply_thread_read(
        &mut self,
        id: &str,
        thread: &str,
        change: omb_backend::registry::BotReadChange<'_>,
    ) {
        if let Some(bot) = self.bots.iter_mut().find(|bot| bot["id"] == id)
            && let Some(task) = tasks_mut(bot).find(|task| task["threadId"] == thread)
        {
            change.apply(task);
        }
    }

    pub(in crate::workspace) fn profile(&mut self, id: &str, patch: &Record) {
        let record = self
            .bots
            .iter_mut()
            .find(|bot| bot["id"] == id)
            .expect("stored bot");
        for (key, value) in patch {
            if matches!(key.as_str(), "avatarUrl" | "voicePlaybackRate") && value.is_null() {
                record.shift_remove(key);
            } else {
                record.insert(key.clone(), value.clone());
            }
        }
    }

    pub(in crate::workspace) fn select(
        &mut self,
        id: &str,
        thread: &str,
        main: &str,
        save: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        let missing = || io::Error::new(io::ErrorKind::NotFound, "no such stored task");
        let record = self
            .bots
            .iter_mut()
            .find(|bot| bot["id"] == id)
            .ok_or_else(missing)?;
        let task = tasks(record)
            .find(|task| task["threadId"] == thread)
            .cloned()
            .ok_or_else(missing)?;
        save()?;
        omb_backend::registry::apply_bot_thread_selection(
            record,
            &Value::Object(task),
            thread,
            main,
        );
        self.unsaved_keeps.remove(id);
        Ok(())
    }

    pub(in crate::workspace) fn reproject(
        &self,
        id: &str,
        thread: &str,
        change: impl FnOnce(&mut Record) -> bool,
    ) -> io::Result<Option<Reprojection>> {
        let missing = || io::Error::new(io::ErrorKind::NotFound, "no such task");
        self.reproject_bot(id, |record| {
            let task = tasks_mut(record)
                .find(|task| task["threadId"] == thread)
                .ok_or_else(missing)?;
            if !change(task) {
                return Ok(false);
            }
            if truthy(task.get("routineRunId")) {
                task.insert("unread".into(), json!(false));
            }
            Ok(true)
        })
    }

    /// A bot with one more task at the end of its list, as Node's `patchBot({ tasks })` leaves it.
    pub(in crate::workspace) fn with_task(
        &self,
        id: &str,
        task: &Value,
    ) -> io::Result<Reprojection> {
        self.reproject_bot(id, |record| {
            record
                .get_mut("tasks")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| unsupported("a bot without a task list"))?
                .push(task.clone());
            Ok(true)
        })?
        .ok_or_else(|| unsupported("a task that changed nothing"))
    }

    /// A bot with these fields of its record set or taken away, as Node's `patchBot` leaves it.
    pub(in crate::workspace) fn with_fields(
        &self,
        id: &str,
        patch: &[(&str, Option<Value>)],
    ) -> io::Result<Reprojection> {
        self.reproject_bot(id, |record| {
            for (key, value) in patch {
                match value {
                    Some(value) => {
                        record.insert((*key).to_owned(), value.clone());
                    }
                    None => {
                        record.shift_remove(*key);
                    }
                }
            }
            Ok(true)
        })?
        .ok_or_else(|| unsupported("fields that changed nothing"))
    }

    pub(in crate::workspace) fn reproject_bot(
        &self,
        id: &str,
        change: impl FnOnce(&mut Record) -> io::Result<bool>,
    ) -> io::Result<Option<Reprojection>> {
        let missing = || io::Error::new(io::ErrorKind::NotFound, "no such task");
        let mut record = self
            .bots
            .iter()
            .find(|bot| bot["id"] == id)
            .ok_or_else(missing)?
            .clone();
        if !change(&mut record)? {
            return Ok(None);
        }
        follow_tasks(&mut record);
        let (main, kept) = keep_main_thread(&mut record)?;
        let pending = kept || self.unsaved_keeps.contains(id);
        let keep = pending
            .then(|| record.get("mainThreadKept")?["id"].as_str())
            .flatten()
            .filter(|kept| {
                tasks(&record).any(|task| {
                    task["threadId"] == *kept
                        && !truthy(task.get("routineRunId"))
                        && !task.contains_key("archivedAt")
                })
            })
            .map(str::to_owned);
        let settings = wire_settings(&record, main.as_deref(), now());
        Ok(Some(Reprojection {
            id: id.to_owned(),
            record,
            pending,
            keep,
            settings,
        }))
    }

    pub(in crate::workspace) fn commit(
        &mut self,
        next: Reprojection,
        keep_saved: bool,
        shown: &mut Value,
    ) {
        if keep_saved && next.keep.is_some() {
            self.unsaved_keeps.remove(&next.id);
        } else if next.pending {
            self.unsaved_keeps.insert(next.id.clone());
        }
        let stored = self
            .bots
            .iter_mut()
            .find(|bot| bot["id"] == next.id.as_str())
            .expect("stored bot");
        *stored = next.record;
        let mut wire = next.settings;
        for key in ["messages", "hasMore", "activeLeafId"] {
            wire.insert(key.into(), shown[key].take());
        }
        keep_live(&mut wire, shown);
        *shown = Value::Object(wire);
    }
}

/// What a running turn shows of itself, which no stored record holds.
fn keep_live(wire: &mut Record, shown: &Value) {
    fn carry(to: &mut Record, from: &Value) {
        for key in ["busy", "activity", "turnStartedAt"] {
            if let Some(value) = from.get(key) {
                to.insert(key.into(), value.clone());
            }
        }
    }
    carry(wire, shown);
    let running = shown["tasks"].as_array().into_iter().flatten();
    for from in running {
        if let Some(to) = tasks_mut(wire).find(|task| task["threadId"] == from["threadId"]) {
            carry(to, from);
        }
    }
}

fn records(values: Vec<Value>) -> io::Result<Vec<Record>> {
    values
        .into_iter()
        .map(|value| match value {
            Value::Object(record) => Ok(record),
            _ => Err(unsupported("a roster entry that is not an object")),
        })
        .collect()
}

fn text<'a>(record: &'a Record, key: &str) -> io::Result<&'a str> {
    record
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| unsupported(format!("a record without a text {key}")))
}

fn optional_text<'a>(record: &'a Record, key: &str) -> io::Result<Option<&'a str>> {
    match record.get(key) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        Some(_) => Err(unsupported(format!("{key} that is not text"))),
    }
}

fn number(record: &Record, key: &str) -> io::Result<Option<f64>> {
    match record.get(key) {
        None => Ok(None),
        Some(Value::Number(value)) => Ok(value.as_f64()),
        Some(_) => Err(unsupported(format!("{key} that is not a number"))),
    }
}

fn set_number(record: &mut Record, key: &str, value: f64) {
    if record.get(key).and_then(Value::as_f64) == Some(value) {
        return;
    }
    let number = if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        Number::from(value as i64)
    } else {
        Number::from_f64(value).expect("finite number")
    };
    record.insert(key.into(), Value::Number(number));
}

fn tasks_mut(record: &mut Record) -> impl Iterator<Item = &mut Record> {
    record
        .get_mut("tasks")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object_mut)
}

fn tasks(record: &Record) -> impl Iterator<Item = &Record> {
    record
        .get("tasks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
}

fn checked_tasks(record: &Record) -> io::Result<()> {
    match record.get("tasks") {
        None => Ok(()),
        Some(Value::Array(tasks))
            if tasks.iter().all(|task| {
                task.as_object()
                    .is_some_and(|task| task["threadId"].is_string())
            }) =>
        {
            Ok(())
        }
        Some(_) => Err(unsupported("tasks that are not thread records")),
    }
}

fn refuse_runtime_state(directory: &Path, bots: &[Record]) -> io::Result<()> {
    let listed = |name: &str, key: Option<&str>| -> io::Result<bool> {
        let bytes = match std::fs::read(directory.join(name)) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
            return Ok(false);
        };
        let list = key.map_or(&value, |key| &value[key]);
        Ok(list.as_array().is_some_and(|list| !list.is_empty()))
    };
    if listed("prepared-threads.json", None)? {
        return Err(unsupported(
            "conversations Node removes as unused prepared threads",
        ));
    }
    let coordinates = std::env::var("OMB_CLAUDE_DISPATCH").as_deref() == Ok("1");
    if !coordinates && listed("handoff-lines.json", Some("lines"))? {
        return Err(unsupported(
            "tracked hand-offs whose status Node reads from its coordinator",
        ));
    }
    if bots.iter().any(|bot| bot.contains_key("browserProfile")) {
        return Err(unsupported(
            "browser profiles Node reconciles with its configuration",
        ));
    }
    Ok(())
}

fn repair_legacy_work_threads(bots: &mut [Record]) -> io::Result<()> {
    for bot in bots
        .iter_mut()
        .filter(|bot| !bot.contains_key("approvalGrant"))
    {
        checked_tasks(bot)?;
        for task in tasks_mut(bot) {
            let opened = task.get("openedBy").and_then(Value::as_object);
            let Some(opened) = opened.filter(|opened| opened.get("kind") == Some(&json!("work")))
            else {
                continue;
            };
            if truthy(opened.get("roomLane"))
                || truthy(task.get("botApi"))
                || task.get("approvalMode") != Some(&json!("ask"))
            {
                continue;
            }
            let at = task["createdAt"]
                .as_f64()
                .or_else(|| opened.get("at").and_then(Value::as_f64));
            if at.is_some_and(|at| at < FULL_ACCESS_DEFAULT_SINCE) {
                for key in ["approvalMode", "autoApprove", "alwaysAllow"] {
                    task.remove(key);
                }
            }
        }
    }
    Ok(())
}

fn normalize_bot(bot: &mut Record) -> io::Result<()> {
    checked_tasks(bot)?;
    bot.insert("busy".into(), json!(false));
    bot.insert("activity".into(), json!("idle"));
    connected_apps(bot)?;
    if let Some(Value::Object(outbound)) = bot.get("outbound")
        && let Some(policy) = outbound
            .get("policy")
            .filter(|policy| *policy == "ask" || *policy == "allow")
        && outbound.len() != 1
    {
        let kept = json!({ "policy": policy });
        bot.insert("outbound".into(), kept);
    }
    if !bot.get("soul").is_some_and(Value::is_string) {
        bot.insert("soul".into(), json!(""));
    }
    let hash = Sha256::digest(bot["soul"].as_str().expect("soul").as_bytes());
    let hash: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
    bot.insert("soulHash".into(), json!(hash));
    if bot
        .get("cloudBackend")
        .is_some_and(|backend| backend != "box" && backend != "vps")
    {
        bot.remove("cloudBackend");
    }
    if bot
        .get("autoStartVps")
        .is_some_and(|start| !start.is_boolean())
    {
        bot.remove("autoStartVps");
    }
    if let Some(managed) = bot.get("managedSections") {
        let valid = truthy(bot.get("chiefOfStaff"))
            && managed.as_array().is_some_and(|sections| {
                sections.len() <= 100
                    && sections
                        .iter()
                        .all(|section| section.as_str().is_some_and(|name| utf16_len(name) <= 60))
            });
        if !valid {
            bot.remove("managedSections");
        }
    }
    if bot
        .get("approvalMode")
        .is_some_and(|mode| !approval_mode(mode))
    {
        bot.remove("approvalMode");
    }
    if let Some(grant) = bot.remove("approvalGrant") {
        revoke_grant(bot, &grant)?;
    }
    avatar(bot);
    Ok(())
}

fn approval_mode(mode: &Value) -> bool {
    mode.as_str()
        .is_some_and(|mode| APPROVAL_MODES.contains(&mode))
}

fn connected_apps(bot: &mut Record) -> io::Result<()> {
    if let Some(Value::Object(scopes)) = bot.get_mut("connectorScopes")
        && let Some(Value::Object(apps)) = scopes.get_mut("apps")
    {
        for slug in RETIRED_APPS {
            apps.remove(slug);
        }
    }
    if let Some(Value::Object(tools)) = bot.get_mut("connectorTools") {
        for slug in RETIRED_APPS {
            tools.remove(slug);
        }
    }
    if !truthy(bot.get("connectorScopes"))
        || !bot.get("connectorTools").is_some_and(Value::is_object)
    {
        return Ok(());
    }
    let Some(apps) = bot["connectorScopes"]
        .get("apps")
        .and_then(Value::as_object)
    else {
        return Err(unsupported("connected app scopes without an app list"));
    };
    let missing: Vec<String> = apps
        .keys()
        .filter(|slug| {
            !bot["connectorTools"]
                .as_object()
                .expect("tools")
                .contains_key(*slug)
        })
        .cloned()
        .collect();
    let tools = bot
        .get_mut("connectorTools")
        .and_then(Value::as_object_mut)
        .expect("tools");
    for slug in missing {
        tools.insert(slug, json!({ "tools": "*" }));
    }
    Ok(())
}

fn revoke_grant(bot: &mut Record, grant: &Value) -> io::Result<()> {
    let Some(grant) = grant.as_object() else {
        return Err(unsupported("an approval grant that is not an object"));
    };
    let ask = |task: &mut Record| {
        task.insert("approvalMode".into(), json!("ask"));
        task.insert("autoApprove".into(), json!(false));
    };
    if grant.get("threadOnly") == Some(&json!(true)) {
        if let Some(thread) = grant.get("threadId")
            && let Some(task) = tasks_mut(bot).find(|task| task.get("threadId") == Some(thread))
        {
            ask(task);
        }
        return Ok(());
    }
    ask(bot);
    for task in tasks_mut(bot) {
        if task
            .get("approvalMode")
            .is_some_and(|mode| mode == "full" || mode == "custom")
        {
            ask(task);
        }
    }
    Ok(())
}

fn avatar(bot: &mut Record) {
    if bot.get("avatarUrl").is_some_and(|url| {
        !url.as_str()
            .is_some_and(omb_backend::settings_status::stored_avatar_url)
    }) {
        bot.remove("avatarUrl");
    }
    if bot.get("avatarCrop").is_some_and(|crop| {
        !crop
            .as_str()
            .is_some_and(|crop| ["mascot", "circle", "rounded", "square"].contains(&crop))
    }) {
        bot.remove("avatarCrop");
    }
    for (key, low, high, neutral, scale) in [
        ("avatarZoom", 1.0, 3.0, 1.0, 100.0),
        ("avatarFocusX", 0.0, 1.0, 0.5, 1000.0),
        ("avatarFocusY", 0.0, 1.0, 0.5, 1000.0),
    ] {
        let Some(value) = bot.get(key) else { continue };
        let clamped = value.as_f64().map_or(neutral, |value| {
            (value.clamp(low, high) * scale).round() / scale
        });
        if clamped == neutral {
            bot.remove(key);
        } else {
            set_number(bot, key, clamped);
        }
    }
}

fn chief_scope(record: &Record) -> io::Result<String> {
    let person = match record.get("defaultBot") {
        Some(Value::Object(default)) => match default.get("person") {
            None | Some(Value::Null) => None,
            Some(Value::String(person)) => Some(person.as_str()),
            Some(_) => return Err(unsupported("a MausBot person that is not text")),
        },
        _ => None,
    };
    let owner = [
        person,
        optional_text(record, "reportsTo")?,
        optional_text(record, "createdBy")?,
    ]
    .into_iter()
    .flatten()
    .map(js_trim)
    .find(|owner| !owner.is_empty());
    Ok(match owner {
        Some(owner) => format!("owner:{}", js_trim(owner).to_lowercase()),
        None => format!(
            "section:{}",
            js_trim(optional_text(record, "section")?.unwrap_or(""))
        ),
    })
}

fn keep_one_chief_per_scope(bots: &mut [Record]) -> io::Result<()> {
    let mut seen = HashSet::new();
    for bot in bots
        .iter_mut()
        .filter(|bot| truthy(bot.get("chiefOfStaff")))
    {
        if seen.insert(chief_scope(bot)?) {
            if truthy(bot.get("hidden")) {
                bot.insert("hidden".into(), json!(false));
            }
            continue;
        }
        bot.insert("chiefOfStaff".into(), json!(false));
        bot.remove("managedSections");
    }
    Ok(())
}

fn grant_list(holder: &Record) -> io::Result<Option<Vec<String>>> {
    match holder.get("alwaysAllow") {
        None => Ok(None),
        Some(Value::Array(keys)) => keys
            .iter()
            .map(|key| {
                key.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| unsupported("an always-allow entry that is not text"))
            })
            .collect::<io::Result<_>>()
            .map(Some),
        Some(_) => Err(unsupported("an always-allow list that is not a list")),
    }
}

fn unique(keys: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for key in keys {
        if !out.contains(&key) {
            out.push(key);
        }
    }
    out
}

fn recover_thread_grants(bots: &mut [Record]) -> io::Result<()> {
    for bot in bots {
        let own = unique(grant_list(bot)?.unwrap_or_default());
        let mut thread_grants = Vec::new();
        for task in tasks(bot) {
            thread_grants.extend(
                grant_list(task)?
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|key| key.starts_with(TOOL_GRANT)),
            );
        }
        let all = unique(own.iter().cloned().chain(thread_grants));
        if all.len() == own.len() {
            continue;
        }
        let kept = if all.len() <= MAX_ALWAYS_ALLOW {
            all.clone()
        } else if own.len() >= MAX_ALWAYS_ALLOW {
            own[own.len() - MAX_ALWAYS_ALLOW..].to_vec()
        } else {
            all[..MAX_ALWAYS_ALLOW].to_vec()
        };
        if kept.len() < all.len() {
            for task in tasks_mut(bot) {
                let Some(keys) = grant_list(task)? else {
                    continue;
                };
                if keys
                    .iter()
                    .any(|key| key.starts_with(TOOL_GRANT) && !kept.contains(key))
                {
                    let kept: Vec<_> = keys
                        .into_iter()
                        .filter(|key| !key.starts_with(TOOL_GRANT) || kept.contains(key))
                        .collect();
                    task.insert("alwaysAllow".into(), json!(kept));
                }
            }
        }
        bot.insert("alwaysAllow".into(), json!(kept));
    }
    Ok(())
}

fn normalize_group(group: &mut Record, bot_ids: &HashSet<String>) -> io::Result<()> {
    group.insert("busyBotId".into(), Value::Null);
    group.remove("turnStartedAt");
    let members: Vec<String> = match group.get("memberIds") {
        Some(Value::Array(ids)) => ids
            .iter()
            .map(|id| {
                id.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| unsupported("a room member that is not text"))
            })
            .collect::<io::Result<_>>()?,
        _ => return Err(unsupported("a room without members")),
    };
    if members.iter().any(|id| id.starts_with("link-")) {
        return Err(unsupported("a room member from another linked place"));
    }
    let dm = truthy(group.get("dm"));
    let members: Vec<String> = if dm {
        members
    } else {
        members
            .into_iter()
            .filter(|id| bot_ids.contains(id))
            .collect()
    };
    group.insert("memberIds".into(), json!(members));
    let responder = default_responder(group.get("defaultResponder"), &members, dm);
    group.insert("defaultResponder".into(), responder);
    for key in ["holds", "heldMessages"] {
        if let Some(Value::Object(held)) = group.get_mut(key) {
            held.retain(|bot, _| members.contains(bot));
        } else if group.get(key).is_some_and(truthy_value) {
            return Err(unsupported("room holds that are not keyed by member"));
        }
    }
    if dm {
        group.remove("tasks");
        return Ok(());
    }
    checked_tasks(group)?;
    if group
        .get("tasks")
        .and_then(Value::as_array)
        .is_none_or(|tasks| tasks.is_empty())
    {
        return Err(unsupported(
            "a room whose first thread Node titles from its transcript",
        ));
    }
    let active = group["tasks"]
        .as_array()
        .expect("room tasks")
        .iter()
        .position(|task| task["threadId"] == group["threadId"])
        .unwrap_or(0);
    let task = group["tasks"][active].clone();
    group.insert("threadId".into(), task["threadId"].clone());
    for key in ["pinnedCwd", "pinnedMessageId"] {
        match task.get(key) {
            Some(value) => group.insert(key.into(), value.clone()),
            None => group.remove(key),
        };
    }
    let read = group
        .get("lastReadMessageId")
        .filter(|id| truthy(Some(id)))
        .cloned();
    let unread =
        truthy(group.get("unread")) && !tasks(group).any(|task| truthy(task.get("unread")));
    let task = group["tasks"][active].as_object_mut().expect("room task");
    if let Some(read) = read
        && !truthy(task.get("lastReadMessageId"))
    {
        task.insert("lastReadMessageId".into(), read);
    }
    if unread {
        task.insert("unread".into(), json!(true));
    }
    Ok(())
}

fn truthy_value(value: &Value) -> bool {
    truthy(Some(value))
}

fn default_responder(value: Option<&Value>, members: &[String], dm: bool) -> Value {
    if dm {
        return json!({ "kind": "mentions" });
    }
    let member = |id: &Value| {
        id.as_str()
            .is_some_and(|id| members.iter().any(|member| member == id))
    };
    if let Some(Value::Object(candidate)) = value {
        match candidate.get("kind").and_then(Value::as_str) {
            Some("everyone") => return json!({ "kind": "everyone" }),
            Some("mentions") => return json!({ "kind": "mentions" }),
            Some("auto") => {
                return match candidate.get("fallbackBotId").filter(|id| member(id)) {
                    Some(id) => json!({ "kind": "auto", "fallbackBotId": id }),
                    None => json!({ "kind": "auto" }),
                };
            }
            Some("member") if candidate.get("botId").is_some_and(member) => {
                return json!({ "kind": "member", "botId": candidate["botId"] });
            }
            _ => {}
        }
    }
    match members.first() {
        Some(first) => json!({ "kind": "member", "botId": first }),
        None => json!({ "kind": "mentions" }),
    }
}

pub(in crate::workspace) fn same_model(a: &Value, b: &Value) -> bool {
    ["instanceId", "model", "effort", "variant"]
        .iter()
        .all(|key| a.get(key) == b.get(key))
}

fn settle_tasks(bot: &mut Record, clear_model_copies: bool) -> io::Result<()> {
    if bot
        .get("projects")
        .and_then(Value::as_array)
        .is_some_and(|projects| {
            projects
                .iter()
                .any(|project| project.get("modelSelection").is_some())
        })
    {
        return Err(unsupported("projects Node rewrites with its emoji rules"));
    }
    if !bot.get("modelSelection").is_some_and(Value::is_object) {
        return Err(unsupported("a bot without a model selection"));
    }
    let model = bot["modelSelection"].clone();
    if bot.get("tasks").is_none_or(Value::is_null) {
        bot.insert("tasks".into(), json!([]));
    }
    checked_tasks(bot)?;
    let selected = bot.get("threadId").cloned();
    let Some(active) = tasks(bot).position(|task| task.get("threadId") == selected.as_ref()) else {
        return Err(unsupported(
            "a bot whose selected thread Node recreates from its transcript",
        ));
    };
    let bot_unread = bot.get("unread").cloned();
    let bot_rewound = bot.get("rewound").cloned();
    let bot_pin = bot.get("pinnedMessageId").cloned();
    for (at, task) in tasks_mut(bot).enumerate() {
        if clear_model_copies
            && task
                .get("modelSelection")
                .is_some_and(|own| own.is_object() && same_model(own, &model))
        {
            task.remove("modelSelection");
        }
        if !task.contains_key("unread") {
            match (at == active, &bot_unread) {
                (true, Some(unread)) => {
                    task.insert("unread".into(), unread.clone());
                }
                (true, None) => {}
                (false, _) => {
                    task.insert("unread".into(), json!(false));
                }
            }
        }
        if truthy(task.get("routineRunId")) && truthy(task.get("unread")) {
            task.insert("unread".into(), json!(false));
        }
        if at == active {
            for (key, value) in [("rewound", &bot_rewound), ("pinnedMessageId", &bot_pin)] {
                if !task.contains_key(key)
                    && let Some(value) = value
                {
                    task.insert(key.into(), value.clone());
                }
            }
        }
        if task
            .get("approvalMode")
            .is_some_and(|mode| !approval_mode(mode))
        {
            task.remove("approvalMode");
        }
        task.insert("busy".into(), json!(false));
        task.insert("activity".into(), json!("idle"));
        task.remove("turnStartedAt");
    }
    follow_tasks(bot);
    Ok(())
}

fn follow_tasks(bot: &mut Record) {
    let selected = bot.get("threadId").cloned();
    let task = tasks(bot)
        .find(|task| task.get("threadId") == selected.as_ref())
        .cloned()
        .expect("selected task");
    for key in ["rewound", "pinnedMessageId"] {
        match task.get(key) {
            Some(value) => bot.insert(key.into(), value.clone()),
            None => bot.remove(key),
        };
    }
    let unread = bot["tasks"]
        .as_array()
        .expect("tasks")
        .iter()
        .any(counts_as_unread);
    bot.insert("unread".into(), json!(unread));
}

fn known_threads(bots: &[Record], groups: &[Record]) -> io::Result<Vec<String>> {
    let mut threads = Vec::new();
    for record in bots.iter().chain(groups) {
        threads.push(text(record, "threadId")?.to_owned());
        for task in tasks(record) {
            threads.push(text(task, "threadId")?.to_owned());
        }
    }
    Ok(threads)
}

fn repair_thread_times(
    history: &History,
    bots: &mut [Record],
    groups: &mut [Record],
) -> io::Result<()> {
    let threads: Vec<String> = bots
        .iter()
        .chain(groups.iter())
        .flat_map(tasks)
        .map(|task| task["threadId"].as_str().expect("thread id").to_owned())
        .collect();
    let threads: Vec<&str> = threads.iter().map(String::as_str).collect();
    let latest = history.newest_ats(&threads, Newest::Message)?;
    let ordering = history.newest_ats(&threads, Newest::Ordering)?;
    for task in bots.iter_mut().chain(groups.iter_mut()).flat_map(tasks_mut) {
        let thread = task["threadId"].as_str().expect("thread id").to_owned();
        let Some(created) = number(task, "createdAt")? else {
            return Err(unsupported("a thread without a creation time"));
        };
        let updated = number(task, "updatedAt")?;
        let order = number(task, "lastThreadOrderAt")?;
        let next = match latest.get(&thread) {
            Some(&from) if updated.is_none_or(|updated| from > updated) => from,
            _ => updated.unwrap_or(created),
        };
        set_number(task, "updatedAt", next);
        if let Some(&from) = ordering.get(&thread) {
            set_number(
                task,
                "lastThreadOrderAt",
                order.unwrap_or(created).max(from),
            );
        }
    }
    Ok(())
}

fn fill_asked_ats(history: &History, bots: &mut [Record]) -> io::Result<()> {
    let threads: Vec<String> = bots
        .iter()
        .flat_map(tasks)
        .filter(|task| !task.contains_key("askedAt") && !truthy(task.get("routineRunId")))
        .map(|task| task["threadId"].as_str().expect("thread id").to_owned())
        .collect();
    let threads: Vec<&str> = threads.iter().map(String::as_str).collect();
    let asked = history.newest_ats(&threads, Newest::PersonLine)?;
    for task in bots.iter_mut().flat_map(tasks_mut) {
        if !task.contains_key("askedAt")
            && !truthy(task.get("routineRunId"))
            && let Some(&at) = asked.get(task["threadId"].as_str().expect("thread id"))
        {
            set_number(task, "askedAt", at);
        }
    }
    Ok(())
}

fn refuse_duplicate_pair_conversations(bots: &[Record]) -> io::Result<()> {
    let ids: HashSet<&str> = bots.iter().filter_map(|bot| bot["id"].as_str()).collect();
    for bot in bots {
        let mut seen = HashSet::new();
        for task in tasks(bot) {
            let Some(opened) = task.get("openedBy").filter(|by| by["kind"] == "pair") else {
                continue;
            };
            if truthy(task.get("closedBy")) {
                continue;
            }
            let id = opened["botId"].as_str().unwrap_or_default();
            let identity = if ids.contains(id) {
                id.to_owned()
            } else {
                let named: Vec<_> = bots
                    .iter()
                    .filter(|bot| bot.get("name") == opened.get("name"))
                    .collect();
                match named.as_slice() {
                    [only] => only["id"].as_str().unwrap_or_default().to_owned(),
                    _ => id.to_owned(),
                }
            };
            if !seen.insert(identity) {
                return Err(unsupported(
                    "pair conversations Node closes at the time it starts",
                ));
            }
        }
    }
    Ok(())
}

fn refuse_missing_default_bot(directory: &Path, bots: &[Record]) -> io::Result<()> {
    let mut marked = 0;
    for bot in bots.iter().filter(|bot| truthy(bot.get("defaultBot"))) {
        let person = match bot["defaultBot"].get("person") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(person)) => js_trim(person).to_lowercase(),
            Some(_) => return Err(unsupported("a MausBot person that is not text")),
        };
        if person.is_empty() {
            marked += 1;
        }
    }
    if marked > 1 {
        return Err(unsupported(
            "several MausBots, all but one of which Node demotes",
        ));
    }
    if marked == 1 {
        return Ok(());
    }
    let ledger = std::fs::read(directory.join("default-bot.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    if ledger.is_some_and(|ledger| {
        ledger["places"]
            .as_object()
            .is_some_and(|places| places.contains_key(""))
    }) {
        return Ok(());
    }
    Err(unsupported("no MausBot, which Node creates at start"))
}

fn refuse_room_usage(directory: &Path, groups: &[Record]) -> io::Result<()> {
    let rooms: HashSet<&str> = groups
        .iter()
        .filter(|group| !truthy(group.get("dm")))
        .filter_map(|group| group["threadId"].as_str())
        .collect();
    if rooms.is_empty() {
        return Ok(());
    }
    let entries = match std::fs::read_dir(directory.join("usage")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let month = name.len() == 13
            && name.ends_with(".jsonl")
            && name[..7].bytes().enumerate().all(|(at, byte)| {
                if at == 4 {
                    byte == b'-'
                } else {
                    byte.is_ascii_digit()
                }
            });
        if !month {
            continue;
        }
        for line in BufReader::new(std::fs::File::open(entry.path())?).split(b'\n') {
            let line = line?;
            if serde_json::from_slice::<Value>(&line)
                .ok()
                .is_some_and(|row| {
                    row["threadId"]
                        .as_str()
                        .is_some_and(|thread| rooms.contains(thread))
                })
            {
                return Err(unsupported("room usage Node totals from its ledger"));
            }
        }
    }
    Ok(())
}

fn approval_mode_for(bot: &Record) -> Value {
    match bot.get("approvalMode") {
        Some(mode) if approval_mode(mode) => mode.clone(),
        _ if bot.get("autoApprove") == Some(&json!(true)) => json!("auto"),
        None => json!("full"),
        Some(_) => json!("ask"),
    }
}

pub(in crate::workspace) fn wire_bot(
    bot: &Record,
    main: Option<&str>,
    history: &History,
    now: f64,
) -> io::Result<Value> {
    let mut wire = wire_settings(bot, main, now);
    let active = text(bot, "threadId")?;
    let page = history
        .page(active, SNAPSHOT_TAIL, Anchor::Latest)?
        .unwrap_or_default();
    wire.extend([
        ("messages".into(), json!(page.messages)),
        ("hasMore".into(), json!(page.has_more)),
        ("activeLeafId".into(), json!(page.active_leaf_id)),
    ]);
    Ok(Value::Object(wire))
}

fn wire_settings(bot: &Record, main: Option<&str>, now: f64) -> Record {
    let model = &bot["modelSelection"];
    let mut wire: Record = bot
        .iter()
        .filter(|(key, _)| !BOT_PRIVATE.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    wire.insert("approvalMode".into(), approval_mode_for(&wire));
    wire.insert("waitingForTeammates".into(), json!(false));
    if let Some(main) = main {
        wire.insert("mainThreadId".into(), json!(main));
    }
    wire.insert(
        "avatarUrl".into(),
        bot.get("avatarUrl").cloned().unwrap_or(Value::Null),
    );
    let shown: Vec<Value> = tasks(bot)
        .map(|task| {
            let mut wired = wire_task(task, model, now);
            let thread = task["threadId"].as_str().expect("thread id");
            if let Some(title) = visible_task_title(task, main == Some(thread)) {
                wired.insert("title".into(), title);
            }
            Value::Object(wired)
        })
        .collect();
    wire.insert("tasks".into(), Value::Array(shown));
    wire
}

/// A task that is not the bot's main conversation as an app reads it.
pub(in crate::workspace) fn wired_new_task(task: &Record, bot_model: &Value) -> Value {
    let mut wired = wire_task(task, bot_model, now());
    if let Some(title) = visible_task_title(task, false) {
        wired.insert("title".into(), title);
    }
    Value::Object(wired)
}

fn wire_task(task: &Record, bot_model: &Value, now: f64) -> Record {
    let mut wire: Record = task
        .iter()
        .filter(|(key, _)| !TASK_PRIVATE.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let own = task.get("modelSelection").filter(|own| !own.is_null());
    wire.insert("modelSelection".into(), own.unwrap_or(bot_model).clone());
    wire.insert(
        "followsBotModel".into(),
        json!(!task.contains_key("modelSelection")),
    );
    if task.get("surfaceSource") == Some(&json!("auto")) && task.contains_key("surface") {
        wire.insert("surfaceAuto".into(), json!(true));
    }
    let asleep = task
        .get("snoozedUntil")
        .and_then(Value::as_f64)
        .is_some_and(|until| until == 0.0 || until > now);
    if !asleep {
        wire.remove("snoozedUntil");
    }
    wire.insert("waitingForTeammates".into(), json!(false));
    wire
}

struct Candidate<'a> {
    thread: &'a str,
    created: f64,
    open: bool,
    visible: bool,
    person: bool,
    asked: Option<f64>,
}

fn oldest<'a>(candidates: &[&Candidate<'a>]) -> Option<&'a str> {
    let visible: Vec<_> = candidates.iter().filter(|task| task.visible).collect();
    let open: Vec<_> = visible.iter().filter(|task| task.open).copied().collect();
    let pool = if open.is_empty() { visible } else { open };
    pool.into_iter()
        .fold(None::<&Candidate>, |oldest, task| match oldest {
            Some(oldest) if task.created >= oldest.created => Some(oldest),
            _ => Some(task),
        })
        .map(|task| task.thread)
}

/// Node's `keepMainThread` as `wireBot` runs it: drops a kept thread saved under an older
/// choice, saves the one to keep, and reports whether the record changed.
fn keep_main_thread(bot: &mut Record) -> io::Result<(Option<String>, bool)> {
    let choice = bot.get("mainThreadChoice").cloned();
    let stale = bot
        .get("mainThreadKept")
        .is_some_and(|kept| kept.get("under") != choice.as_ref());
    if stale {
        bot.remove("mainThreadKept");
    }
    let (main, keep) = choose_main_thread(bot)?;
    if let Some(keep) = &keep {
        let mut kept = json!({ "id": keep });
        if let Some(choice) = choice {
            kept["under"] = choice;
        }
        bot.insert("mainThreadKept".into(), kept);
    }
    Ok((main, stale || keep.is_some()))
}

#[cfg(test)]
fn main_thread(bot: &Record) -> io::Result<Option<String>> {
    Ok(choose_main_thread(bot)?.0)
}

fn choose_main_thread(bot: &Record) -> io::Result<(Option<String>, Option<String>)> {
    let candidates: Vec<Candidate> = tasks(bot)
        .map(|task| {
            let visible = !truthy(task.get("routineRunId"));
            Ok(Candidate {
                thread: task["threadId"].as_str().expect("thread id"),
                created: number(task, "createdAt")?
                    .ok_or_else(|| unsupported("a thread without a creation time"))?,
                open: visible && !task.contains_key("archivedAt"),
                visible,
                person: !truthy(task.get("openedBy")),
                asked: number(task, "askedAt")?,
            })
        })
        .collect::<io::Result<_>>()?;
    let choice = bot
        .get("mainThreadChoice")
        .and_then(Value::as_str)
        .filter(|choice| !choice.is_empty());
    let kept = bot
        .get("mainThreadKept")
        .filter(|kept| kept.get("under").and_then(Value::as_str) == choice);
    let saved = kept
        .and_then(|kept| kept.get("id").and_then(Value::as_str))
        .filter(|id| !id.is_empty())
        .or(choice);
    let live: Vec<&Candidate> = candidates.iter().filter(|task| task.open).collect();
    let keep = match saved {
        Some(saved) if live.iter().any(|task| task.thread == saved) => None,
        _ => live
            .iter()
            .fold(None::<&&Candidate>, |latest, task| {
                if task.asked.unwrap_or(-1.0)
                    > latest.and_then(|latest| latest.asked).unwrap_or(-1.0)
                {
                    Some(task)
                } else {
                    latest
                }
            })
            .map(|task| task.thread)
            .or_else(|| {
                live.iter()
                    .find(|task| bot.get("threadId").and_then(Value::as_str) == Some(task.thread))
                    .map(|task| task.thread)
            })
            .or_else(|| oldest(&live)),
    };
    let kept = keep.map(str::to_owned);
    let chosen = keep.or(saved);
    if let Some(chosen) = chosen
        && live.iter().any(|task| task.thread == chosen)
    {
        return Ok((Some(chosen.to_owned()), kept));
    }
    let people: Vec<_> = live.iter().filter(|task| task.person).copied().collect();
    let all: Vec<_> = candidates.iter().collect();
    Ok((
        oldest(&people).or_else(|| oldest(&all)).map(str::to_owned),
        kept,
    ))
}

fn chief_level(bot: &Record) -> io::Result<bool> {
    if bot.get("chiefOfStaff") == Some(&json!(true)) {
        return Ok(true);
    }
    if !truthy(bot.get("defaultBot")) {
        return Ok(false);
    }
    match bot["defaultBot"]
        .get("person")
        .and_then(Value::as_str)
        .map(js_trim)
    {
        None | Some("") => Ok(true),
        Some(_) => Err(unsupported(
            "a member's MausBot whose level depends on Team Cloud roles",
        )),
    }
}

/// `chiefAbsentFrom` for a room whose members or department changed, among the bots as the folder holds them.
pub(in crate::workspace) fn room_chief_absent(room: &Value, bots: &[Value]) -> io::Result<Value> {
    let record = |value: &Value| {
        value
            .as_object()
            .cloned()
            .ok_or_else(|| unsupported("a roster entry that is not a record"))
    };
    let bots: Vec<Record> = bots.iter().map(record).collect::<io::Result<_>>()?;
    chief_absent(&record(room)?, &bots)
}

fn chief_absent(group: &Record, bots: &[Record]) -> io::Result<Value> {
    if truthy(group.get("dm")) {
        return Ok(Value::Null);
    }
    let scope = format!(
        "section:{}",
        js_trim(optional_text(group, "section")?.unwrap_or(""))
    );
    let mut chief = None;
    for bot in bots {
        if truthy(bot.get("chiefOfStaff"))
            && !truthy(bot.get("hidden"))
            && chief_scope(bot)? == scope
        {
            chief = Some(bot);
            break;
        }
    }
    let members = group["memberIds"].as_array().expect("room members");
    let mut here = false;
    for bot in bots {
        if !truthy(bot.get("hidden")) && members.contains(&bot["id"]) && chief_level(bot)? {
            here = true;
        }
    }
    Ok(match chief {
        Some(chief) if !here => json!({ "botId": chief["id"], "name": chief.get("name") }),
        _ => Value::Null,
    })
}

fn wire_group(group: &Record, bots: &[Record], history: &History) -> io::Result<Value> {
    let page = history
        .page(text(group, "threadId")?, MESSAGE_PAGE_MAX, Anchor::Latest)?
        .unwrap_or_default();
    wire_group_with(group, bots, page)
}

fn wire_group_with(group: &Record, bots: &[Record], page: Page) -> io::Result<Value> {
    let mut wire: Record = group
        .iter()
        .filter(|(key, _)| key.as_str() != "installedPackage")
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    if !truthy(group.get("dm")) {
        let shown: Vec<Value> = tasks(group)
            .map(|task| {
                let mut task = task.clone();
                task.insert("working".into(), json!(false));
                task.insert("busyBotId".into(), Value::Null);
                Value::Object(task)
            })
            .collect();
        wire.insert("tasks".into(), Value::Array(shown));
    }
    for key in ["description", "turnTimeoutMinutes"] {
        if wire.get(key).is_none() {
            wire.insert(key.into(), Value::Null);
        }
    }
    wire.extend([
        ("usage".into(), Value::Null),
        ("memberContext".into(), Value::Null),
        ("busyBotId".into(), Value::Null),
        ("working".into(), json!(false)),
        ("queue".into(), json!([])),
        ("chiefAbsent".into(), chief_absent(group, bots)?),
    ]);
    let mut room = Value::Object(wire);
    group_snapshot_page(&mut room, page);
    Ok(room)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bot(tasks: Value, extra: Value) -> Record {
        let mut record = Map::from_iter([
            ("threadId".into(), json!("selected")),
            ("tasks".into(), tasks),
        ]);
        record.extend(extra.as_object().unwrap().clone());
        record
    }

    #[test]
    fn a_running_turn_stays_shown_as_running_when_its_bot_is_rebuilt() {
        let idle = json!([
            { "threadId": "selected", "busy": false, "activity": "idle" },
            { "threadId": "new", "busy": false, "activity": "idle" },
        ]);
        let mut wire = bot(idle, json!({ "busy": false, "activity": "idle" }));
        let shown = json!({ "busy": true, "activity": "working", "tasks": [
            { "threadId": "selected", "busy": true, "activity": "working", "turnStartedAt": 5, "title": "old" },
            { "threadId": "gone", "busy": true, "activity": "working" },
        ]});
        keep_live(&mut wire, &shown);
        assert_eq!(
            (&wire["busy"], &wire["activity"]),
            (&json!(true), &json!("working"))
        );
        assert_eq!(
            wire["tasks"],
            json!([
                { "threadId": "selected", "busy": true, "activity": "working", "turnStartedAt": 5 },
                { "threadId": "new", "busy": false, "activity": "idle" },
            ])
        );
    }

    #[test]
    fn main_thread_follows_the_saved_choice_then_the_latest_person_line() {
        let tasks = json!([
            { "threadId": "selected", "createdAt": 3 },
            { "threadId": "asked", "createdAt": 2, "askedAt": 9 },
            { "threadId": "oldest", "createdAt": 1, "archivedAt": 0 },
            { "threadId": "run", "createdAt": 0, "routineRunId": "r" },
        ]);
        for (extra, expected) in [
            (json!({}), "asked"),
            (json!({ "mainThreadChoice": "selected" }), "selected"),
            (json!({ "mainThreadChoice": "oldest" }), "asked"),
            (
                json!({ "mainThreadKept": { "id": "selected" } }),
                "selected",
            ),
            (
                json!({ "mainThreadChoice": "asked", "mainThreadKept": { "id": "selected" } }),
                "asked",
            ),
        ] {
            assert_eq!(
                main_thread(&bot(tasks.clone(), extra)).unwrap().as_deref(),
                Some(expected)
            );
        }
    }

    #[test]
    fn a_pending_elevation_is_revoked_and_unknown_levels_fall_back() {
        let mut record = bot(
            json!([{ "threadId": "selected", "createdAt": 1, "approvalMode": "custom" }]),
            json!({ "approvalMode": "full", "approvalGrant": { "requestId": "r", "mode": "full", "phase": "prepared" } }),
        );
        normalize_bot(&mut record).unwrap();
        assert_eq!(record["approvalMode"], "ask");
        assert_eq!(record["tasks"][0]["approvalMode"], "ask");
        assert!(!record.contains_key("approvalGrant"));
        for (stored, expected) in [
            (json!({}), "full"),
            (json!({ "approvalMode": "bogus" }), "ask"),
            (json!({ "autoApprove": true }), "auto"),
        ] {
            assert_eq!(approval_mode_for(stored.as_object().unwrap()), expected);
        }
    }
}
