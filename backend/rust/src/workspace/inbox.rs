mod js;
mod person_wait;

use super::history::{History, ReadSlots};
use super::{CompanionRead, FixtureRouter, workspace_reader};
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use js::{clip, number, string, truthy};
use omb_backend::workspace_lease::WorkspaceLease;
use person_wait::{Wait, WaitKind, person_wait};
use rustix::fs::{Mode, OFlags};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Number, Value, json};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::sync::{Arc, RwLock};

/// `openPersonWait`: the kind of the newest thing on this branch, oldest row first, that waits on the person.
pub(in crate::workspace) fn open_person_wait(path: &[Value]) -> Option<&'static str> {
    path.iter()
        .rev()
        .find_map(person_wait)
        .map(|wait| match wait.kind {
            WaitKind::Approval => "approval",
            WaitKind::Question => "question",
            WaitKind::Review => "review",
            WaitKind::Password => "password",
            WaitKind::SignIn => "sign-in",
            WaitKind::Connect => "connect",
        })
}

pub(super) const FILE: &str = "place-inbox.json";
const MAX_ROWS: usize = 2_000;
const ID_CHARS: usize = 512;
const NAME_CHARS: usize = 200;
const TEXT_CHARS: usize = 2_000;
// Node's compact JSON can use six bytes per code point, plus keys and punctuation.
const MAX_BYTES: usize = 512 + MAX_ROWS * (6 * (8 * ID_CHARS + 2 * NAME_CHARS + TEXT_CHARS) + 512);
const VIEW_ROWS: usize = 200;
const ROW_TEXT_MAX: usize = 4_000;
const NEEDS_YOU_WINDOW_MS: f64 = 7.0 * 24.0 * 60.0 * 60_000.0;
const READ_BUDGET: usize = 8 * 1024 * 1024;
const KEEP_MS: f64 = 30.0 * 24.0 * 60.0 * 60_000.0;
const PEER_CARD_TOOLS: [&str; 3] = ["ask_bot", "delegate_bot", "post_to_room"];
const YOUR_COMPUTER_TOOL: &str = "use_your_computer";

#[derive(Debug, Default)]
pub(super) struct DurableInbox {
    lines: Vec<Line>,
    seen_asks: HashSet<String>,
    seen_ask_order: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Line {
    pub(super) id: String,
    pub(super) bot_id: String,
    pub(super) thread_id: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) group_id: Option<String>,
    pub(super) kind: LineKind,
    pub(super) from: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) working_for: Option<WorkingFor>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) guest: Option<String>,
    pub(super) text: String,
    #[serde(serialize_with = "js_number")]
    pub(super) at: Number,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) seen: Option<bool>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) done: Option<bool>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) job: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) until_reply: Option<bool>,
    /// Node parses lines in schema order but sets `seen` on the parsed object afterwards,
    /// so a line marked seen while open writes the key last.
    #[serde(
        skip_deserializing,
        rename(serialize = "seen"),
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) marked_seen: Option<bool>,
}

fn js_number<S: Serializer>(number: &Number, serializer: S) -> Result<S::Ok, S::Error> {
    match number.as_f64() {
        Some(at) if at.fract() == 0.0 && at.abs() < 9_007_199_254_740_992.0 => {
            serializer.serialize_i64(at as i64)
        }
        _ => number.serialize(serializer),
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum LineKind {
    Message,
    Result,
    Notice,
}

impl LineKind {
    fn name(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Result => "result",
            Self::Notice => "notice",
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct WorkingFor {
    pub(super) bot_id: String,
    pub(super) name: String,
}

fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    value: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(value).map(Some)
}

fn valid_id(value: &str) -> bool {
    !value.is_empty() && value.chars().count() <= ID_CHARS
}

impl Line {
    fn seen(&self) -> bool {
        self.seen == Some(true) || self.marked_seen == Some(true)
    }

    fn valid(&self) -> bool {
        [&self.id, &self.bot_id, &self.thread_id]
            .into_iter()
            .chain(self.group_id.as_ref())
            .chain(self.guest.as_ref())
            .chain(self.job.as_ref())
            .all(|id| valid_id(id))
            && self
                .working_for
                .as_ref()
                .is_none_or(|bot| valid_id(&bot.bot_id) && bot.name.chars().count() <= NAME_CHARS)
            && self.from.chars().count() <= NAME_CHARS
            && self.text.chars().count() <= TEXT_CHARS
    }
}

impl DurableInbox {
    pub(super) fn read(lease: &WorkspaceLease) -> io::Result<Option<Self>> {
        let file = match rustix::fs::open(
            lease.directory().join(FILE),
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(file) => std::fs::File::from(file),
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if metadata.len() > MAX_BYTES as u64 {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let mut bytes = Vec::new();
        file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > MAX_BYTES {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        Self::decode(&bytes).map(Some)
    }

    fn decode(bytes: &[u8]) -> io::Result<Self> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Disk {
            version: f64,
            lines: Vec<Line>,
            seen_asks: Vec<String>,
        }
        let mut disk: Disk = serde_json::from_str(&String::from_utf8_lossy(bytes))
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        if disk.version != 1.0
            || disk.lines.len() > MAX_ROWS
            || disk.seen_asks.len() > MAX_ROWS
            || !disk.lines.iter().all(Line::valid)
            || !disk.seen_asks.iter().all(|id| valid_id(id))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid inbox file",
            ));
        }
        disk.lines.retain(|line| {
            !(line.kind == LineKind::Result
                && line.working_for.is_some()
                && line.job.as_ref().is_some_and(|job| job != &line.thread_id))
        });
        let mut seen_asks = HashSet::new();
        let mut seen_ask_order = Vec::new();
        for id in disk.seen_asks {
            if seen_asks.insert(id.clone()) {
                seen_ask_order.push(id);
            }
        }
        Ok(Self {
            lines: disk.lines,
            seen_asks,
            seen_ask_order,
        })
    }

    fn save(&mut self, lease: &WorkspaceLease, now: f64) -> io::Result<()> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Disk<'a> {
            version: u8,
            lines: &'a [Line],
            seen_asks: &'a [String],
        }
        self.lines
            .retain(|line| now - line.at.as_f64().unwrap_or(f64::NAN) < KEEP_MS);
        let excess = self.lines.len().saturating_sub(MAX_ROWS);
        self.lines.drain(..excess);
        let asks = &self.seen_ask_order[self.seen_ask_order.len().saturating_sub(MAX_ROWS)..];
        let mut bytes = serde_json::to_vec(&Disk {
            version: 1,
            lines: &self.lines,
            seen_asks: asks,
        })?;
        bytes.push(b'\n');
        let directory = lease.directory();
        let mut staged = tempfile::Builder::new()
            .prefix(".place-inbox.")
            .suffix(".tmp")
            .tempfile_in(directory)?;
        staged.write_all(&bytes)?;
        staged.as_file().sync_all()?;
        staged
            .persist(directory.join(FILE))
            .map(drop)
            .map_err(|failed| failed.error)
    }

    #[cfg(feature = "contract-fixture")]
    pub(super) fn visible(&self, sees: impl Fn(&str) -> bool) -> impl Iterator<Item = &Line> {
        self.owners_lines()
            .filter(move |line| sees(&line.thread_id))
    }

    #[cfg(feature = "contract-fixture")]
    pub(super) fn empty() -> Self {
        Self::default()
    }

    #[cfg(feature = "contract-fixture")]
    pub(super) fn seen_asks(&self) -> &HashSet<String> {
        &self.seen_asks
    }

    #[cfg(feature = "contract-fixture")]
    pub(super) fn mark_line_read(
        &mut self,
        id: &str,
        read: bool,
        shown: impl Fn(&Line) -> bool,
    ) -> bool {
        let Some(line) = self
            .lines
            .iter_mut()
            .find(|line| line.id == id && shown(line))
        else {
            return false;
        };
        match line.seen {
            Some(_) => line.seen = Some(read),
            None => line.marked_seen = Some(read),
        }
        true
    }

    #[cfg(feature = "contract-fixture")]
    pub(super) fn mark_all_read(&mut self, shown: impl Fn(&Line) -> bool) {
        for line in self.lines.iter_mut().filter(|line| shown(line)) {
            match line.seen {
                Some(_) => line.seen = Some(true),
                None => line.marked_seen = Some(true),
            }
        }
    }

    #[cfg(feature = "contract-fixture")]
    pub(super) fn mark_line_done(&mut self, id: &str, shown: impl Fn(&Line) -> bool) -> bool {
        let Some(line) = self
            .lines
            .iter_mut()
            .find(|line| line.id == id && shown(line))
        else {
            return false;
        };
        line.done = Some(true);
        match line.seen {
            Some(_) => line.seen = Some(true),
            None => line.marked_seen = Some(true),
        }
        true
    }

    #[cfg(feature = "contract-fixture")]
    pub(super) fn mark_ask_read(&mut self, id: &str, read: bool) {
        if read {
            if self.seen_asks.insert(id.to_owned()) {
                self.seen_ask_order.push(id.to_owned());
            }
        } else {
            self.seen_asks.remove(id);
            self.seen_ask_order.retain(|seen| seen != id);
        }
    }

    #[cfg(feature = "contract-fixture")]
    pub(super) fn save_compat(&mut self, lease: &WorkspaceLease) -> io::Result<()> {
        self.save(lease, now_ms())
    }

    fn owners_lines(&self) -> impl Iterator<Item = &Line> {
        self.lines.iter().filter(|line| line.guest.is_none())
    }
}

struct OwnerTask {
    thread: String,
    title: Option<Value>,
    closed: bool,
}

struct Owner {
    id: Value,
    name: Option<Value>,
    dm: bool,
    tasks: Vec<OwnerTask>,
    task_by_thread: HashMap<String, usize>,
}

impl Owner {
    fn new(record: &Value) -> Self {
        let tasks: Vec<OwnerTask> = record
            .get("tasks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|task| {
                Some(OwnerTask {
                    thread: task.get("threadId")?.as_str()?.to_owned(),
                    title: task.get("title").cloned(),
                    closed: truthy(task.get("closedBy")),
                })
            })
            .collect();
        let mut task_by_thread = HashMap::new();
        for (index, task) in tasks.iter().enumerate() {
            task_by_thread.entry(task.thread.clone()).or_insert(index);
        }
        Self {
            id: record.get("id").cloned().unwrap_or(Value::Null),
            name: record.get("name").cloned(),
            dm: truthy(record.get("dm")),
            tasks,
            task_by_thread,
        }
    }

    fn task(&self, thread: &str) -> Option<&OwnerTask> {
        self.task_by_thread
            .get(thread)
            .map(|&index| &self.tasks[index])
    }

    fn from(&self) -> Value {
        let mut from = Map::new();
        if let Some(name) = &self.name {
            from.insert("name".into(), name.clone());
        }
        from.insert("botId".into(), self.id.clone());
        Value::Object(from)
    }
}

pub(super) struct Roster {
    bots: Vec<Owner>,
    groups: Vec<Owner>,
    bot_by_id: HashMap<String, usize>,
    bot_by_thread: HashMap<String, usize>,
    group_by_thread: HashMap<String, usize>,
}

fn index_threads(owners: &[Owner], records: &[Value]) -> HashMap<String, usize> {
    let mut index = HashMap::new();
    for (at, (owner, record)) in owners.iter().zip(records).enumerate() {
        let main = record.get("threadId").and_then(Value::as_str);
        for thread in main
            .into_iter()
            .chain(owner.tasks.iter().map(|task| task.thread.as_str()))
        {
            index.entry(thread.to_owned()).or_insert(at);
        }
    }
    index
}

impl Roster {
    pub(super) fn new(bots: &[Value], groups: &[Value]) -> Self {
        let owners = |records: &[Value]| records.iter().map(Owner::new).collect::<Vec<_>>();
        let (bot_owners, group_owners) = (owners(bots), owners(groups));
        let mut bot_by_id = HashMap::new();
        for (at, bot) in bot_owners.iter().enumerate() {
            if let Some(id) = bot.id.as_str() {
                bot_by_id.entry(id.to_owned()).or_insert(at);
            }
        }
        Self {
            bot_by_thread: index_threads(&bot_owners, bots),
            group_by_thread: index_threads(&group_owners, groups),
            bots: bot_owners,
            groups: group_owners,
            bot_by_id,
        }
    }

    fn bot(&self, id: &str) -> Option<&Owner> {
        self.bot_by_id.get(id).map(|&at| &self.bots[at])
    }

    fn bot_by_thread(&self, thread: &str) -> Option<&Owner> {
        self.bot_by_thread.get(thread).map(|&at| &self.bots[at])
    }

    fn group_by_thread(&self, thread: &str) -> Option<&Owner> {
        self.group_by_thread.get(thread).map(|&at| &self.groups[at])
    }

    fn owns_thread(&self, thread: &str) -> bool {
        self.bot_by_thread.contains_key(thread) || self.group_by_thread.contains_key(thread)
    }

    fn closed(&self, thread: &str) -> bool {
        let task_closed = |owner: Option<&Owner>, room: bool| {
            owner
                .filter(|owner| !(room && owner.dm))
                .and_then(|owner| owner.task(thread))
                .is_some_and(|task| task.closed)
        };
        task_closed(self.bot_by_thread(thread), false)
            || task_closed(self.group_by_thread(thread), true)
    }

    fn title(&self, bot: &str, thread: &str) -> Value {
        let present = |value: Option<&Value>| value.filter(|value| !value.is_null()).cloned();
        self.group_by_thread(thread)
            .and_then(|group| present(group.name.as_ref()))
            .or_else(|| present(self.bot(bot)?.task(thread)?.title.as_ref()))
            .or_else(|| present(self.bot(bot)?.name.as_ref()))
            .unwrap_or_else(|| json!(""))
    }

    fn origin(&self, bot: &Value, thread: &str, message: Option<&str>) -> Value {
        let mut origin = Map::new();
        origin.insert("botId".into(), bot.clone());
        origin.insert("threadId".into(), json!(thread));
        origin.insert("title".into(), self.title(&string(Some(bot)), thread));
        if let Some(group) = self.group_by_thread(thread) {
            origin.insert("groupId".into(), group.id.clone());
        }
        if let Some(message) = message {
            origin.insert("messageId".into(), json!(message));
        }
        Value::Object(origin)
    }
}

pub(super) struct OpenCard {
    pub(super) thread: String,
    pub(super) id: String,
    pub(super) at: Option<Number>,
    pub(super) card: Option<String>,
    pub(super) from_bot: Option<String>,
    pub(super) copy_of: Option<String>,
}

pub(super) struct ToolCard {
    pub(super) thread: String,
    pub(super) id: String,
    pub(super) tool: String,
}

#[derive(Default)]
pub(super) struct Thread {
    messages: Vec<Value>,
    active_leaf: Option<String>,
}

impl Thread {
    pub(super) fn new(mut messages: Vec<Value>, active_leaf: Option<String>) -> Self {
        let mut previous = Value::Null;
        for message in &mut messages {
            if let Some(fields) = message.as_object_mut() {
                fields.entry("parentId").or_insert(previous);
            }
            previous = message.get("id").cloned().unwrap_or(Value::Null);
        }
        Self {
            messages,
            active_leaf,
        }
    }

    fn find(&self, id: &str) -> Option<&Value> {
        self.messages.iter().find(|message| message["id"] == id)
    }

    fn active_path(&self) -> Vec<&Value> {
        let by_id: HashMap<&str, &Value> = self
            .messages
            .iter()
            .filter_map(|message| Some((message.get("id")?.as_str()?, message)))
            .collect();
        let mut path = Vec::new();
        let mut current = self.active_leaf.as_deref().and_then(|leaf| by_id.get(leaf));
        while let Some(&message) = current {
            if path.len() == self.messages.len() {
                break;
            }
            path.push(message);
            current = message
                .get("parentId")
                .and_then(Value::as_str)
                .filter(|parent| !parent.is_empty())
                .and_then(|parent| by_id.get(parent));
        }
        path.reverse();
        path
    }
}

pub(super) trait InboxMessages {
    fn open_cards(&mut self) -> io::Result<Vec<OpenCard>>;
    fn threads_with_cards_since(&mut self, since: f64) -> io::Result<Vec<String>>;
    fn tool_cards(&mut self, tools: &[&str]) -> io::Result<Vec<ToolCard>>;
    fn thread(&mut self, thread: &str) -> io::Result<Thread>;
    fn newest_message_id(&mut self, thread: &str) -> io::Result<Option<String>>;
}

struct Threads<'a, M> {
    messages: &'a mut M,
    loaded: HashMap<String, Thread>,
    closed_at_boot: HashSet<(String, String)>,
}

impl<'a, M: InboxMessages> Threads<'a, M> {
    fn new(messages: &'a mut M, roster: &Roster) -> io::Result<Self> {
        let tools = [PEER_CARD_TOOLS.as_slice(), &[YOUR_COMPUTER_TOOL]].concat();
        let closed_at_boot = messages
            .tool_cards(&tools)?
            .into_iter()
            .filter(|card| card.tool == YOUR_COMPUTER_TOOL || roster.owns_thread(&card.thread))
            .map(|card| (card.thread, card.id))
            .collect();
        Ok(Self {
            messages,
            loaded: HashMap::new(),
            closed_at_boot,
        })
    }

    fn get(&mut self, thread: &str) -> io::Result<&Thread> {
        if !self.loaded.contains_key(thread) {
            let mut loaded = self.messages.thread(thread)?;
            for message in &mut loaded.messages {
                let key = (thread.to_owned(), string(message.get("id")));
                if message["kind"] != "options" || !self.closed_at_boot.contains(&key) {
                    continue;
                }
                if let Some(card) = message.get_mut("card").and_then(Value::as_object_mut)
                    && truthy(card.get("requestId"))
                    && !truthy(card.get("answered"))
                    && !truthy(card.get("dismissed"))
                {
                    card.insert("answered".into(), json!("deny"));
                    card.insert("dismissed".into(), json!(true));
                }
            }
            self.loaded.insert(thread.to_owned(), loaded);
        }
        Ok(&self.loaded[thread])
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    NeedsYou,
    Info,
    Done,
}

struct Listed {
    row: Map<String, Value>,
    at: f64,
    tab: Tab,
    copy_of: Option<String>,
}

#[derive(Default)]
struct Asks {
    rows: Vec<Listed>,
    keys: HashMap<String, usize>,
}

impl Asks {
    fn set(&mut self, key: String, listed: Listed) {
        match self.keys.get(&key) {
            Some(&at) => self.rows[at] = listed,
            None => {
                self.keys.insert(key, self.rows.len());
                self.rows.push(listed);
            }
        }
    }
}

pub(super) struct Inbox {
    durable: DurableInbox,
    roster: Roster,
}

pub(super) type SharedInbox = Arc<RwLock<Inbox>>;

fn counts_for_you(row: &Map<String, Value>) -> bool {
    let activity = row["kind"] == "result";
    !activity && (row["tab"] == "needs-you" || (row["tab"] == "info" && row["unread"] == true))
}

impl Inbox {
    pub(super) fn replace_roster(&mut self, bots: &[Value], groups: &[Value]) {
        self.roster = Roster::new(bots, groups);
    }
    #[cfg(feature = "contract-fixture")]
    pub(super) fn replace_durable(&mut self, durable: DurableInbox) {
        self.durable = durable;
    }

    pub(super) fn load(lease: &WorkspaceLease, roster: Roster) -> Self {
        let durable = match DurableInbox::read(lease) {
            Ok(durable) => durable.unwrap_or_default(),
            Err(error) => {
                eprintln!(
                    "place inbox: {FILE} is unreadable or not an inbox file ({error}); listing none of its lines"
                );
                DurableInbox::default()
            }
        };
        Self { durable, roster }
    }

    pub(super) fn seen(&mut self, lease: &WorkspaceLease, thread: &str) -> io::Result<()> {
        let mut changed = false;
        for line in &mut self.durable.lines {
            if line.thread_id == thread && !line.seen() && line.guest.is_none() {
                match line.seen {
                    Some(_) => line.seen = Some(true),
                    None => line.marked_seen = Some(true),
                }
                changed = true;
            }
        }
        if !changed {
            return Ok(());
        }
        self.durable.save(lease, now_ms())
    }

    pub(super) fn retitle(&mut self, bot: &str, thread: &str, title: &Value) {
        if let Some(&at) = self.roster.bot_by_id.get(bot) {
            let owner = &mut self.roster.bots[at];
            if let Some(&task) = owner.task_by_thread.get(thread) {
                owner.tasks[task].title = Some(title.clone());
            }
        }
    }

    fn ask_row(
        &self,
        bot: &Owner,
        thread: &str,
        wait_id: &str,
        text: &str,
        at: Option<Value>,
    ) -> Map<String, Value> {
        let mut row = Map::new();
        row.insert("id".into(), json!(wait_id));
        row.insert("kind".into(), json!("ask"));
        row.insert("tab".into(), json!("needs-you"));
        row.insert("from".into(), bot.from());
        row.insert(
            "origin".into(),
            self.roster.origin(&bot.id, thread, Some(wait_id)),
        );
        row.insert("text".into(), json!(clip(text, ROW_TEXT_MAX)));
        if let Some(at) = at {
            row.insert("at".into(), at);
        }
        row.insert(
            "unread".into(),
            json!(!self.durable.seen_asks.contains(wait_id)),
        );
        row
    }

    fn rests_on(
        &self,
        threads: &mut Threads<'_, impl InboxMessages>,
        thread: &str,
        now: f64,
    ) -> io::Result<Option<Wait>> {
        if self.roster.closed(thread) {
            return Ok(None);
        }
        let room = self.roster.group_by_thread(thread).is_some();
        let path = threads.get(thread)?.active_path();
        let past_window = |wait: &Wait| now - wait.at() >= NEEDS_YOU_WINDOW_MS;
        let card = person_wait::resting_on_person(&path, room).filter(|card| !past_window(card));
        let ask = person_wait::resting_routine_ask(&path, now - NEEDS_YOU_WINDOW_MS);
        Ok(match (card, ask) {
            (Some(card), Some(ask)) if card.at() >= ask.at() => Some(card),
            (Some(card), None) => Some(card),
            (_, ask) => ask,
        })
    }

    fn waiting(
        &self,
        threads: &mut Threads<'_, impl InboxMessages>,
        now: f64,
    ) -> io::Result<Vec<(String, Wait, &Owner)>> {
        let mut waiting = Vec::new();
        for thread in threads
            .messages
            .threads_with_cards_since(now - NEEDS_YOU_WINDOW_MS)?
        {
            let Some(wait) = self.rests_on(threads, &thread, now)? else {
                continue;
            };
            if now - wait.at() >= NEEDS_YOU_WINDOW_MS {
                continue;
            }
            let asker = wait
                .bot
                .as_deref()
                .and_then(|bot| self.roster.bot(bot))
                .or_else(|| self.roster.bot_by_thread(&thread));
            if let Some(asker) = asker {
                waiting.push((thread, wait, asker));
            }
        }
        waiting
            .sort_by(|(_, a, _), (_, b, _)| b.at().partial_cmp(&a.at()).unwrap_or(Ordering::Equal));
        Ok(waiting)
    }

    fn asks(
        &self,
        threads: &mut Threads<'_, impl InboxMessages>,
        now: f64,
    ) -> io::Result<Vec<Listed>> {
        let mut asks = Asks::default();
        let mut overtaken: HashMap<String, HashSet<String>> = HashMap::new();
        for open in threads.messages.open_cards()? {
            if threads
                .closed_at_boot
                .contains(&(open.thread.clone(), open.id.clone()))
            {
                continue;
            }
            let Some(card) = open
                .card
                .as_deref()
                .and_then(|card| serde_json::from_str::<Value>(card).ok())
            else {
                continue;
            };
            if !truthy(Some(&card)) {
                continue;
            }
            let at = open.at.map(Value::Number);
            let row = json!({ "id": open.id, "at": at, "kind": "options", "card": card });
            if person_wait(&row).is_none() {
                continue;
            }
            if !overtaken.contains_key(&open.thread) {
                let room = self.roster.group_by_thread(&open.thread).is_some();
                let passed = person_wait::overtaken_questions(
                    &threads.get(&open.thread)?.active_path(),
                    room,
                );
                overtaken.insert(open.thread.clone(), passed);
            }
            if overtaken[&open.thread].contains(&open.id) || self.roster.closed(&open.thread) {
                continue;
            }
            let owner = self.roster.bot_by_thread(&open.thread);
            let Some(bot) = open
                .from_bot
                .as_deref()
                .filter(|bot| !bot.is_empty())
                .and_then(|bot| self.roster.bot(bot))
                .or(owner)
            else {
                continue;
            };
            let text = [card.get("subtitle"), card.get("title")]
                .into_iter()
                .find(|value| truthy(*value))
                .and_then(|value| value?.as_str())
                .unwrap_or_default()
                .to_owned();
            let mut row = self.ask_row(bot, &open.thread, &open.id, &text, at.clone());
            let key = format!("{}\u{0}{}", open.thread, string(card.get("requestId")));
            row.insert("card".into(), card);
            asks.set(
                key,
                Listed {
                    row,
                    at: number(at.as_ref()),
                    tab: Tab::NeedsYou,
                    copy_of: open.copy_of.filter(|copy| !copy.is_empty()),
                },
            );
        }
        let listed: HashSet<String> = asks
            .rows
            .iter()
            .map(|listed| string(listed.row.get("id")))
            .collect();
        for (thread, wait, bot) in self.waiting(threads, now)? {
            if listed.contains(&wait.message_id) {
                continue;
            }
            let Some(said) = threads.get(&thread)?.find(&wait.message_id).cloned() else {
                continue;
            };
            let card = (said["kind"] == "options")
                .then(|| said.get("card"))
                .flatten()
                .filter(|card| truthy(Some(card)));
            if card.is_some_and(|card| !truthy(card.get("requestId"))) {
                continue;
            }
            let mut row =
                self.ask_row(bot, &thread, &wait.message_id, &wait.label, wait.at.clone());
            for (key, value) in [
                ("card", card),
                ("secret", said.get("secret")),
                ("signIn", said.get("signIn")),
                ("connector", said.get("connector")),
            ] {
                if let Some(value) = value.filter(|value| truthy(Some(value))) {
                    row.insert(key.into(), value.clone());
                }
            }
            asks.set(
                wait.message_id.clone(),
                Listed {
                    row,
                    at: wait.at(),
                    tab: Tab::NeedsYou,
                    copy_of: None,
                },
            );
        }
        Ok(asks.rows)
    }

    fn answered_there(
        threads: &mut Threads<'_, impl InboxMessages>,
        line: &Line,
    ) -> io::Result<bool> {
        if line.kind != LineKind::Message {
            return Ok(false);
        }
        let since = line.at.as_f64().unwrap_or(f64::NAN);
        Ok(threads
            .get(&line.thread_id)?
            .messages
            .iter()
            .rev()
            .take_while(|said| number(said.get("at")) >= since)
            .any(|said| {
                said.get("role").and_then(Value::as_str) == Some("user")
                    && !truthy(said.get("peerAsk"))
                    && !truthy(said.get("relayed"))
                    && said.get("via").and_then(Value::as_str) != Some("api")
                    && (line.until_reply != Some(true)
                        || said.get("replyToId").and_then(Value::as_str) == Some(line.id.as_str()))
            }))
    }

    fn line_row(
        &self,
        threads: &mut Threads<'_, impl InboxMessages>,
        line: &Line,
    ) -> io::Result<Listed> {
        let read_work = line.kind == LineKind::Result && line.seen();
        let tab = if line.done == Some(true) || Self::answered_there(threads, line)? || read_work {
            Tab::Done
        } else {
            Tab::Info
        };
        let focus = match line.kind {
            LineKind::Message => Some(line.id.clone()),
            _ => threads.messages.newest_message_id(&line.thread_id)?,
        };
        let mut row = Map::new();
        row.insert("id".into(), json!(line.id));
        row.insert("kind".into(), json!(line.kind.name()));
        row.insert(
            "tab".into(),
            json!(if tab == Tab::Done { "done" } else { "info" }),
        );
        row.insert(
            "from".into(),
            json!({ "name": line.from, "botId": line.bot_id }),
        );
        if let Some(handed) = &line.working_for {
            row.insert(
                "workingFor".into(),
                json!({ "botId": handed.bot_id, "name": handed.name }),
            );
        }
        let mut origin = Map::new();
        origin.insert("botId".into(), json!(line.bot_id));
        origin.insert("threadId".into(), json!(line.thread_id));
        origin.insert(
            "title".into(),
            self.roster.title(&line.bot_id, &line.thread_id),
        );
        if let Some(group) = &line.group_id {
            origin.insert("groupId".into(), json!(group));
        }
        if let Some(focus) = focus {
            origin.insert("messageId".into(), json!(focus));
        }
        row.insert("origin".into(), Value::Object(origin));
        row.insert("text".into(), json!(clip(&line.text, ROW_TEXT_MAX)));
        row.insert("at".into(), Value::Number(line.at.clone()));
        row.insert("unread".into(), json!(!line.seen()));
        if line.kind == LineKind::Message {
            row.insert("replies".into(), json!(true));
        }
        Ok(Listed {
            row,
            at: line.at.as_f64().unwrap_or(f64::NAN),
            tab,
            copy_of: None,
        })
    }

    fn view(
        &self,
        messages: &mut impl InboxMessages,
        now: f64,
    ) -> io::Result<Vec<Map<String, Value>>> {
        let mut threads = Threads::new(messages, &self.roster)?;
        let mut visible = self.asks(&mut threads, now)?;
        for line in self.durable.owners_lines() {
            visible.push(self.line_row(&mut threads, line)?);
        }
        visible.sort_by(|a, b| b.at.partial_cmp(&a.at).unwrap_or(Ordering::Equal));
        let (settled, active): (Vec<_>, Vec<_>) =
            visible.into_iter().partition(|row| row.tab == Tab::Done);
        let kept: Vec<Listed> = active.into_iter().chain(settled).take(VIEW_ROWS).collect();
        let shown: HashSet<String> = kept
            .iter()
            .map(|listed| string(listed.row.get("id")))
            .collect();
        Ok(kept
            .into_iter()
            .filter(|listed| {
                !listed
                    .copy_of
                    .as_ref()
                    .is_some_and(|copy| shown.contains(copy))
            })
            .map(|listed| listed.row)
            .collect())
    }
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

#[derive(Clone)]
struct InboxReads {
    app: FixtureRouter,
    history: Arc<History>,
    inbox: SharedInbox,
    slots: ReadSlots,
}

pub(super) fn router(app: FixtureRouter, history: Arc<History>, inbox: SharedInbox) -> Router {
    Router::new()
        .route("/api/inbox", get(view))
        .route("/api/inbox/count", get(count))
        .with_state(InboxReads {
            app,
            history,
            inbox,
            slots: ReadSlots::new(2, 16),
        })
}

type Rows = Vec<Map<String, Value>>;

async fn answer(
    reads: InboxReads,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    render: fn(Rows) -> Value,
) -> Response {
    let peer = match workspace_reader(&reads.app, &headers, companion) {
        Ok(peer) => peer,
        Err(refusal) => return *refusal,
    };
    let Some(permit) = reads.slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let read = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        reads.history.inbox_snapshot(READ_BUDGET, |messages| {
            reads
                .inbox
                .read()
                .expect("inbox lock")
                .view(messages, now_ms())
        })
    })
    .await;
    match read {
        Ok(Ok(rows)) => {
            let visible = peer.visibility(
                &reads
                    .app
                    .workspace
                    .state
                    .lock()
                    .expect("workspace lock")
                    .snapshot,
            );
            let rows = rows
                .into_iter()
                .filter(|row| visible.inbox_row(row))
                .collect();
            let mut body = render(rows);
            if peer.companion() {
                super::scrub(&mut body);
            }
            peer.response(Json(body).into_response())
        }
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "couldn't read the inbox" })),
        )
            .into_response(),
    }
}

async fn view(
    State(reads): State<InboxReads>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
) -> Response {
    answer(
        reads,
        headers,
        companion,
        |rows| json!({ "botId": null, "threadId": null, "rows": rows, "anchor": null }),
    )
    .await
}

async fn count(
    State(reads): State<InboxReads>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
) -> Response {
    answer(
        reads,
        headers,
        companion,
        |rows| json!({ "count": rows.iter().filter(|row| counts_for_you(row)).count() }),
    )
    .await
}

#[cfg(test)]
mod tests;
