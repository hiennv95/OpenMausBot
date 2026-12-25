//! What a bot does with threads from its own turn: list, name, file and close them, and choose its main one (pinned Node
//! server/routes/internal-threads.ts, for a conversation of its own; this server runs no turns in rooms).
use super::handoff::{bot_of, name_of, sender_of};
use super::status::{queued_reason, recently_settled};
use super::{Coordinator, Reads, Turns, held, text, thread_of};
use crate::workspace::claude_dispatch::publish_row;
use crate::workspace::harness_roster::WorkspaceRoster;
use crate::workspace::line_language;
use crate::workspace::turn_target::TurnTarget;
use crate::workspace::writable::{bot_own, cloud_merge};
use omb_backend::harness_mcp::coordinate::Call;
use omb_backend::harness_mcp::{
    Calling, Roster, RosterSource, THREADS_PAGE, ThreadCall, chief_manages, folded_title,
    handoff_problem, is_project_emoji, reachable_ids, supported,
};
use omb_backend::js_data::trim;
use omb_backend::registry::{BotThreadMetadata, Part, ThreadArchive, ThreadTimestamp, read_part};
use omb_backend::runtime_record::{Filter, Rec};
use omb_backend::skills::manage::server_line;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::Arc;

pub(super) type Reply = (u16, Value);

const FOLDER_NAME_MAX: usize = 80;
const RESULTS: &str = " · Results";
const OWN_THREAD: &str = "not ported to the Rust backend: opening a thread on yourself (the turn it starts belongs to no person's message)";
const NOT_YOURS: &str = "this conversation is not one of your own threads";

pub(super) fn refused(status: u16, error: impl Into<String>) -> Reply {
    (status, json!({"error": error.into()}))
}

fn unsaved(cause: &io::Error) -> Reply {
    eprintln!("coordinator: a bot's change to its threads was not saved: {cause}");
    refused(500, "The change could not be saved")
}

pub(super) fn now() -> u64 {
    crate::workspace::now_ms().unwrap_or(0)
}

fn array<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value[key].as_array().into_iter().flatten()
}

fn task_in<'a>(bot: &'a Value, thread: &str) -> Option<&'a Value> {
    array(bot, "tasks").find(|task| task["threadId"] == thread)
}

/// A bot never sees a conversation of the Bot API's.
fn shown(task: &Value) -> bool {
    task["botApi"] != true
}

fn title_of(task: &Value) -> &str {
    task["title"].as_str().unwrap_or("")
}

/// The bots as the store keeps them: the apps are shown another title for a main conversation nobody named.
struct Stored(Vec<Value>);

impl Stored {
    fn read(lease: &WorkspaceLease) -> io::Result<Self> {
        match read_part(lease.directory(), Part::Bots) {
            Ok(Value::Array(bots)) => Ok(Self(bots)),
            Ok(_) => Err(io::ErrorKind::InvalidData.into()),
            Err(_) => Err(io::Error::other("the stored bots could not be read")),
        }
    }

    fn bot(&self, id: &str) -> Option<&Value> {
        self.0.iter().find(|bot| bot["id"] == id)
    }

    fn task(&self, bot: &str, thread: &str) -> Option<&Value> {
        task_in(self.bot(bot)?, thread)
    }
}

/// One line of `list_threads`, before what it is doing now is looked up.
struct Listed<'a> {
    bot: &'a Value,
    task: &'a Value,
    opened_at: f64,
    opened_by: Option<&'a Value>,
}

/// The live hand-off rows of the threads on one page.
#[derive(Default)]
struct Activity {
    awaiting: HashSet<String>,
    direct: HashSet<String>,
    queued: HashMap<(String, String), Rec>,
}

impl Activity {
    fn of(rows: Vec<Rec>, page: &HashSet<(String, String)>) -> Self {
        let mut out = Self::default();
        for row in rows {
            let thread = thread_of(&row).to_owned();
            let direct = !row["assignee"]["destination"]["groupId"].is_string();
            if text(&row, "status") == "needs_input" {
                out.awaiting.insert(thread.clone());
            }
            if !direct {
                continue;
            }
            out.direct.insert(thread.clone());
            let key = (
                row["assignee"]["botId"].as_str().unwrap_or("").to_owned(),
                thread,
            );
            if text(&row, "status") == "queued" && page.contains(&key) {
                out.queued.entry(key).or_insert(row);
            }
        }
        out
    }
}

fn opened_at(task: &Value) -> f64 {
    task["openedBy"]["at"]
        .as_f64()
        .or_else(|| task["createdAt"].as_f64())
        .unwrap_or(0.0)
}

/// `chiefTidies`: a Chief of Staff may tidy a thread that a bot it manages opened on a bot it manages.
fn chief_tidies(roster: &Roster, from: &str, task: &Value, owner: &str) -> bool {
    task["routineRunId"].as_str().is_none_or(str::is_empty)
        && task["openedBy"]["botId"]
            .as_str()
            .is_some_and(|opener| chief_manages(roster, from, opener, owner))
}

/// The caller's own threads, and on the teammates it reaches the ones it opened or, as their Chief, may tidy.
fn visible<'a>(
    stored: &'a Stored,
    roster: &Roster,
    from: &str,
    peers: &[String],
) -> Vec<Listed<'a>> {
    let mut out = Vec::new();
    if let Some(bot) = stored.bot(from) {
        out.extend(
            array(bot, "tasks")
                .filter(|task| shown(task))
                .map(|task| Listed {
                    bot,
                    task,
                    opened_at: opened_at(task),
                    opened_by: None,
                }),
        );
    }
    for bot in peers.iter().filter_map(|id| stored.bot(id)) {
        for task in array(bot, "tasks") {
            let opener = &task["openedBy"];
            if !opener.is_object() || !shown(task) {
                continue;
            }
            let mine = opener["botId"] == from;
            if !mine && !chief_tidies(roster, from, task, bot["id"].as_str().unwrap_or("")) {
                continue;
            }
            out.push(Listed {
                bot,
                task,
                opened_at: opener["at"].as_f64().unwrap_or(0.0),
                opened_by: (!mine).then(|| &opener["name"]),
            });
        }
    }
    out.sort_by(|a, b| b.opened_at.total_cmp(&a.opened_at));
    out
}

fn page_of<T>(rows: Vec<T>, page: u64) -> Vec<T> {
    let start =
        usize::try_from((page - 1).saturating_mul(THREADS_PAGE as u64)).unwrap_or(usize::MAX);
    rows.into_iter().skip(start).take(THREADS_PAGE).collect()
}

/// `text(field)` of a body where a missing or null one is `None` and any other type an error.
fn optional<'a>(body: &'a Value, key: &str) -> Result<Option<&'a str>, ()> {
    match &body[key] {
        Value::Null => Ok(None),
        Value::String(text) => Ok(Some(text)),
        _ => Err(()),
    }
}

fn folders_named<'a>(folders: &'a [Value], name: &str) -> Vec<&'a Value> {
    let wanted = name.to_lowercase();
    folders
        .iter()
        .filter(|folder| {
            folder["name"]
                .as_str()
                .is_some_and(|name| name.to_lowercase() == wanted)
        })
        .collect()
}

/// The folder a move names by id or name; none takes the thread out of its folder.
fn wanted_folder(folders: &[Value], wanted: &str) -> Result<Option<Value>, Reply> {
    if let Some(folder) = folders.iter().find(|folder| folder["id"] == wanted) {
        return Ok(Some(folder.clone()));
    }
    if wanted.is_empty() {
        return Ok(None);
    }
    match folders_named(folders, wanted).as_slice() {
        [] => Err(refused(
            404,
            format!(
                "you have no folder named \"{wanted}\" — create it first, or call chat_folders with action list"
            ),
        )),
        [one] => Ok(Some((*one).clone())),
        many => Err(refused(
            409,
            format!(
                "you have {} folders named \"{wanted}\" — use the folder id from chat_folders list",
                many.len()
            ),
        )),
    }
}

/// One call, with everything it reads and writes held for its length.
pub(super) struct Work<'a> {
    pub(super) this: &'a Coordinator,
    pub(super) reads: &'a Reads,
    pub(super) turns: &'a Turns,
    pub(super) lease: &'a WorkspaceLease,
    pub(super) calling: &'a Calling,
}

impl Coordinator {
    pub(in crate::workspace) async fn thread_call(
        self: Arc<Self>,
        calling: Calling,
        call: ThreadCall,
        body: Value,
    ) -> Reply {
        let (Some(reads), Some(turns)) = (self.reads(), held(&self.turns).clone()) else {
            return refused(503, "The workspace is closing");
        };
        if call == ThreadCall::Open {
            return self.open_thread(&reads, calling, &body).await;
        }
        let lease = reads.lease.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || {
            let work = Work {
                this: &self,
                reads: &reads,
                turns: &turns,
                lease: &lease,
                calling: &calling,
            };
            work.answer(&call, &body)
                .unwrap_or_else(|cause| unsaved(&cause))
        })
        .await
        .unwrap_or_else(|_| refused(500, "The call could not be finished"))
    }
}

/// What `start_thread` asks for, checked as far as the teammate it names.
struct Opening {
    title: String,
    message: String,
    target: Option<String>,
    folder: String,
}

/// The route's own reading of the body, or its 400.
fn opening(body: &Value) -> Result<Opening, Reply> {
    let said = |key: &str| {
        body.get(key)
            .filter(|value| !value.is_null())
            .map(|value| trim(&omb_backend::routines::js_to_string(value)).to_owned())
            .unwrap_or_default()
    };
    let (title, message) = (said("title"), said("message"));
    if title.is_empty() || message.is_empty() {
        return Err(refused(400, "title and message are required"));
    }
    if title.encode_utf16().count() > FOLDER_NAME_MAX {
        return Err(refused(400, "title must be at most 80 characters"));
    }
    if title.contains(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')) {
        return Err(refused(400, "title must fit on one line"));
    }
    let text = |key: &str| body[key].as_str().map(trim).unwrap_or("").to_owned();
    Ok(Opening {
        title,
        message,
        target: Some(text("toBotId")).filter(|id| !id.is_empty()),
        folder: text("folder"),
    })
}

/// The id of the folder `wanted` names on `bot`, by id or name.
fn folder_of(bot: &Value, wanted: &str) -> Result<Option<String>, Reply> {
    if wanted.is_empty() {
        return Ok(None);
    }
    let folders: Vec<&Value> = array(bot, "projects").collect();
    let name = |folder: &Value| folder["name"].as_str().unwrap_or("").to_owned();
    let found = folders.iter().find(|folder| {
        folder["id"] == wanted || trim(&name(folder)).to_lowercase() == wanted.to_lowercase()
    });
    if let Some(id) = found.and_then(|folder| folder["id"].as_str()) {
        return Ok(Some(id.to_owned()));
    }
    let names: Vec<String> = folders.iter().map(|folder| name(folder)).collect();
    Err(refused(
        400,
        format!(
            "@{} has no folder named \"{wanted}\"{}",
            name_of(bot),
            if names.is_empty() {
                " — it has no folders; leave folder out".to_owned()
            } else {
                format!(" — the folders are: {}", names.join(", "))
            }
        ),
    ))
}

impl Coordinator {
    /// `start_thread` on a teammate: a hand-off in a new thread with the title given.
    async fn open_thread(self: &Arc<Self>, reads: &Reads, calling: Calling, body: &Value) -> Reply {
        let opening = match opening(body) {
            Ok(opening) => opening,
            Err(refusal) => return refusal,
        };
        let id = opening.target.as_deref().unwrap_or(&calling.bot_id);
        let Some(target) = bot_of(reads, id) else {
            return refused(404, "no such bot");
        };
        let project = match folder_of(&target, &opening.folder) {
            Ok(project) => project,
            Err(refusal) => return refusal,
        };
        let own = id == calling.bot_id;
        if body.get("modelSelection").is_some() && !own {
            return refused(400, "model_selection is only for threads on yourself");
        }
        if body["helper"] == true && (body["reportBack"] != true || !own || project.is_some()) {
            return refused(
                400,
                "helper works only with report_back true, on yourself, outside folders. Add report_back and leave folder out, or leave helper out.",
            );
        }
        if own {
            return refused(501, OWN_THREAD);
        }
        let source = WorkspaceRoster {
            workspace: Arc::downgrade(&reads.app.workspace),
            directory: reads.lease.lock().await.directory().to_owned(),
        };
        let Some(roster) = source.roster() else {
            return refused(500, "The bots could not be read");
        };
        if let Err(why) = supported(&roster) {
            return refused(501, format!("not ported to the Rust backend: {}", why.0));
        }
        if let Some(problem) = handoff_problem(&roster, &calling.bot_id, id, false) {
            return refused(403, problem);
        }
        let call = Call {
            group_id: None,
            bot_ids: vec![id.to_owned()],
            message: opening.message,
            reason: None,
            rework: false,
            thread: "new".to_owned(),
            title: Some(opening.title),
            resume: true,
            consult: false,
            in_my_folder: None,
            done_when: None,
            answers: None,
            files: Vec::new(),
            passed: Vec::new(),
            project,
            one_shot: false,
        };
        let targets = call.bot_ids.clone();
        self.coordinate(calling, call, targets).await
    }
}

impl Work<'_> {
    fn answer(&self, call: &ThreadCall, body: &Value) -> io::Result<Reply> {
        let stored = Stored::read(self.lease)?;
        match call {
            ThreadCall::List { page } => self.list(&stored, *page),
            ThreadCall::Open => Ok(refused(500, "The call could not be finished")),
            ThreadCall::Title => self.rename(&stored, body),
            ThreadCall::Main => self.main(&stored, body),
            ThreadCall::Folders => Ok(self.folders(&stored)),
            ThreadCall::NewFolder => self.new_folder(&stored, body),
            ThreadCall::MoveToFolder => Ok(self.move_to_folder(&stored, body)),
            ThreadCall::Close { thread } => self.close(&stored, thread, body),
            ThreadCall::CreateRoom => self.create_room(body),
            ThreadCall::ManageRoom => self.manage_room(body),
            ThreadCall::PostToRoom => self.post_to_room(body),
        }
    }

    pub(super) fn from(&self) -> &str {
        &self.calling.bot_id
    }

    pub(super) fn here(&self) -> &str {
        &self.calling.thread_id
    }

    /// The teammates the caller may reach, or why this server cannot tell.
    pub(super) fn roster(&self) -> Result<(Roster, Vec<String>), Reply> {
        let source = WorkspaceRoster {
            workspace: Arc::downgrade(&self.reads.app.workspace),
            directory: self.lease.directory().to_owned(),
        };
        let Some(roster) = source.roster() else {
            return Err(refused(500, "The bots could not be read"));
        };
        if let Err(why) = supported(&roster) {
            return Err(refused(
                501,
                format!("not ported to the Rust backend: {}", why.0),
            ));
        }
        let peers = reachable_ids(&roster, self.from());
        Ok((roster, peers))
    }

    fn live(&self) -> io::Result<Vec<Rec>> {
        self.this
            .with_runtime(self.reads, self.lease, &self.turns.dispatch, |runtime| {
                runtime.store().all(&Filter {
                    non_terminal: true,
                    ..Filter::default()
                })
            })
    }

    /// The person's messages waiting for a turn in this conversation.
    fn has_queue(&self, bot: &str, thread: &str) -> io::Result<bool> {
        let queues = self
            .reads
            .history
            .queued_chips(|owner, one| owner == bot && one == thread)?;
        Ok(!queues[thread].is_null())
    }

    fn list(&self, stored: &Stored, page: u64) -> io::Result<Reply> {
        let (roster, peers) = match self.roster() {
            Ok(found) => found,
            Err(refusal) => return Ok(refusal),
        };
        let readable = |row: &Rec| {
            let bot = row["assignee"]["botId"].as_str().unwrap_or("");
            (bot == self.from() || peers.iter().any(|peer| peer == bot))
                && stored.task(bot, thread_of(row)).is_none_or(shown)
        };
        let recent =
            self.this
                .with_runtime(self.reads, self.lease, &self.turns.dispatch, |runtime| {
                    recently_settled(
                        self.reads,
                        runtime,
                        (self.here(), self.from()),
                        now(),
                        &readable,
                    )
                })?;
        let all = visible(stored, &roster, self.from(), &peers);
        let total = all.len();
        let selected = page_of(all, page);
        let keys: HashSet<(String, String)> = selected
            .iter()
            .map(|one| {
                (
                    one.bot["id"].as_str().unwrap_or("").to_owned(),
                    one.task["threadId"].as_str().unwrap_or("").to_owned(),
                )
            })
            .collect();
        let activity = if selected.is_empty() {
            Activity::default()
        } else {
            Activity::of(self.live()?, &keys)
        };
        let threads = selected
            .iter()
            .map(|one| self.line(stored, one, &activity))
            .collect::<io::Result<Vec<_>>>()?;
        Ok((
            200,
            json!({
                "threads": threads, "total": total, "page": page, "pageSize": THREADS_PAGE,
                "recentlySettled": recent,
            }),
        ))
    }

    fn line(&self, stored: &Stored, one: &Listed<'_>, activity: &Activity) -> io::Result<Value> {
        let bot = one.bot["id"].as_str().unwrap_or("");
        let thread = one.task["threadId"].as_str().unwrap_or("");
        // What a thread is doing is on the live task; the stored one has only what outlives a restart.
        let live = bot_of(self.reads, bot)
            .and_then(|bot| task_in(&bot, thread).cloned())
            .unwrap_or_else(|| one.task.clone());
        let closed = live["closedBy"].is_object();
        let state = if (!closed && live["activity"] == "waiting-on-you")
            || activity.awaiting.contains(thread)
        {
            "waiting-on-you"
        } else if self.turns.dispatch.engaged(thread) {
            "running"
        } else if activity.direct.contains(thread) || self.has_queue(bot, thread)? {
            "queued"
        } else if closed {
            "closed"
        } else {
            "idle"
        };
        let own = bot == self.from();
        let mut line = json!({
            "threadId": thread, "botId": bot, "botName": one.bot["name"], "title": title_of(one.task),
            "state": state, "unread": live["unread"] == true, "openedAt": number(one.opened_at),
        });
        if let Some(id) = one.task["openedBy"].get("delegationId") {
            line["delegationId"] = id.clone();
        }
        line["own"] = json!(own);
        let node = (state == "queued")
            .then(|| activity.queued.get(&(bot.to_owned(), thread.to_owned())))
            .flatten();
        if let Some(node) = node {
            let titles = |thread: &str| {
                stored
                    .task(bot, thread)
                    .filter(|task| shown(task))
                    .map(|task| title_of(task).to_owned())
            };
            line["waiting"] = json!(queued_reason(
                self.reads,
                &self.turns.dispatch,
                node,
                own.then_some(&titles as &dyn Fn(&str) -> Option<String>),
            ));
            line["delegationId"] = node["id"].clone();
        }
        if let Some(name) = one.opened_by {
            line["openedBy"] = name.clone();
        }
        if live["archivedAt"].is_number() {
            line["archived"] = json!(true);
        }
        Ok(line)
    }

    fn rename(&self, stored: &Stored, body: &Value) -> io::Result<Reply> {
        let title = folded_title(body["title"].as_str().unwrap_or(""));
        if title.is_empty() {
            return Ok(refused(400, "rename_thread needs a title: one short line"));
        }
        let Some(task) = stored.task(self.from(), self.here()) else {
            return Ok(refused(404, NOT_YOURS));
        };
        let previous = title_of(task);
        if task["routineRunId"]
            .as_str()
            .is_some_and(|run| !run.is_empty())
            || previous.ends_with(RESULTS)
        {
            return Ok(refused(
                409,
                format!("#{previous} holds an automation's results and keeps its name"),
            ));
        }
        let Ok(edit) = BotThreadMetadata::new(Some(&title), None) else {
            return Ok(refused(400, "title ends in a split UTF-16 character"));
        };
        let saved = bot_own::edit_thread(
            &self.reads.app.workspace,
            &self.turns.writes.cloud(),
            self.lease,
            (self.from(), self.here()),
            &edit,
            false,
        )?;
        Ok((
            200,
            json!({"renamed": true, "title": saved, "previous": previous}),
        ))
    }

    fn main(&self, stored: &Stored, body: &Value) -> io::Result<Reply> {
        let choose = |choice: Option<&str>| {
            bot_own::choose_main(
                &self.reads.app.workspace,
                &self.turns.writes.cloud(),
                self.lease,
                self.from(),
                choice,
            )
        };
        if body["clear"] == true {
            choose(None)?;
            return Ok((200, json!({"cleared": true})));
        }
        let thread = body["mainThreadId"]
            .as_str()
            .map(trim)
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| self.here());
        let Some(task) = stored.task(self.from(), thread).filter(|task| shown(task)) else {
            return Ok(refused(
                404,
                "that is not one of your own threads (a room's thread or a teammate's cannot be your main thread) — call list_threads",
            ));
        };
        let why = if task["routineRunId"]
            .as_str()
            .is_some_and(|run| !run.is_empty())
        {
            Some("it holds an automation run")
        } else {
            task["archivedAt"].is_number().then_some("it is archived")
        };
        if let Some(why) = why {
            return Ok(refused(
                409,
                format!("#{} cannot be your main thread: {why}", title_of(task)),
            ));
        }
        choose(Some(thread))?;
        Ok((200, json!({"threadId": thread, "title": title_of(task)})))
    }

    fn own_folders(&self, stored: &Stored) -> Vec<Value> {
        stored
            .bot(self.from())
            .map(|bot| array(bot, "projects").cloned().collect())
            .unwrap_or_default()
    }

    fn folders(&self, stored: &Stored) -> Reply {
        let folders: Vec<Value> = self
            .own_folders(stored)
            .into_iter()
            .map(|mut folder| {
                let threads: Vec<Value> = stored
                    .bot(self.from())
                    .into_iter()
                    .flat_map(|bot| array(bot, "tasks"))
                    .filter(|task| {
                        shown(task)
                            && task["projectId"].is_string()
                            && task["projectId"] == folder["id"]
                    })
                    .map(|task| json!({"threadId": task["threadId"], "title": title_of(task)}))
                    .collect();
                folder["threads"] = json!(threads);
                folder
            })
            .collect();
        (200, json!({"folders": folders}))
    }

    fn new_folder(&self, stored: &Stored, body: &Value) -> io::Result<Reply> {
        let name = trim(body["name"].as_str().unwrap_or(""));
        if name.is_empty() || name.encode_utf16().count() > FOLDER_NAME_MAX {
            return Ok(refused(
                400,
                "the folder needs a name of 1 to 80 characters",
            ));
        }
        let emoji = match optional(body, "emoji") {
            Ok(emoji) if emoji.is_none_or(is_project_emoji) => emoji,
            _ => {
                return Ok(refused(400, "emoji must be a single emoji, or left out"));
            }
        };
        let mut folders = self.own_folders(stored);
        if let Some(existing) = folders_named(&folders, name).first() {
            return Ok((200, json!({"folder": existing, "existed": true})));
        }
        let Some(active) = bot_of(self.reads, self.from())
            .and_then(|bot| bot["threadId"].as_str().map(str::to_owned))
        else {
            return Ok(refused(404, "your bot is gone"));
        };
        let mut folder = json!({"id": uuid::Uuid::new_v4().to_string(), "name": name});
        if let Some(emoji) = emoji {
            folder["emoji"] = json!(emoji);
        }
        folders.push(folder.clone());
        cloud_merge::bot_fields(
            &self.reads.app.workspace,
            &self.turns.writes.cloud(),
            self.lease,
            self.from(),
            &active,
            &[("projects", Some(Value::Array(folders)))],
        )?;
        Ok((200, json!({"folder": folder})))
    }

    fn move_to_folder(&self, stored: &Stored, body: &Value) -> Reply {
        let Ok(asked) = optional(body, "moveThreadId") else {
            return refused(
                400,
                "thread_id must be a thread id from list_threads, or left out for this thread",
            );
        };
        let Some(wanted) = body["folder"].as_str() else {
            return refused(
                400,
                "folder must be a folder name or id, or \"\" to take the thread out of its folder",
            );
        };
        let thread = asked
            .map(trim)
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| self.here());
        let Some(task) = stored.task(self.from(), thread).filter(|task| shown(task)) else {
            return refused(
                404,
                "that is not one of your own threads (a room's thread or a teammate's stays where it is) — call list_threads",
            );
        };
        let folder = match wanted_folder(&self.own_folders(stored), trim(wanted)) {
            Ok(folder) => folder,
            Err(refusal) => return refusal,
        };
        let mut fields = Map::new();
        fields.insert(
            "projectId".into(),
            folder
                .as_ref()
                .map_or(Value::Null, |folder| folder["id"].clone()),
        );
        if let Err(cause) = self.change((self.from(), thread), fields) {
            return unsaved(&cause);
        }
        (
            200,
            json!({"threadId": thread, "title": title_of(task), "folder": folder}),
        )
    }

    /// `change_task`, telling the caller when it was not saved.
    fn change(&self, at: (&str, &str), fields: Map<String, Value>) -> io::Result<()> {
        omb_backend::registry::patch_bot_thread(self.lease, at.0, at.1, &fields)?;
        self.this
            .change_task(self.reads, self.turns, self.lease, at, fields, false);
        Ok(())
    }

    fn archive(&self, at: (&str, &str), when: u64) -> io::Result<()> {
        let when = ThreadTimestamp::new(when.into())
            .ok_or_else(|| io::Error::other("the clock gives no time to archive at"))?;
        let edit = BotThreadMetadata::new(None, None)?.with_archive(ThreadArchive::Archived(when));
        bot_own::edit_thread(
            &self.reads.app.workspace,
            &self.turns.writes.cloud(),
            self.lease,
            at,
            &edit,
            true,
        )
        .map(drop)
    }

    fn close(&self, stored: &Stored, thread: &str, body: &Value) -> io::Result<Reply> {
        let archive = match body.get("archive") {
            None => false,
            Some(Value::Bool(archive)) => *archive,
            Some(_) => {
                return Ok(refused(400, "archive must be true or false, or left out"));
            }
        };
        let (roster, peers) = match self.roster() {
            Ok(found) => found,
            Err(refusal) => return Ok(refusal),
        };
        let found = std::iter::once(self.from())
            .chain(peers.iter().map(String::as_str))
            .find_map(|id| stored.task(id, thread).map(|task| (id, task)))
            .filter(|(_, task)| shown(task));
        let Some((owner, task)) = found else {
            return Ok(refused(
                404,
                "no such thread — call list_threads for the ones you can see",
            ));
        };
        if owner != self.from()
            && task["openedBy"]["botId"] != self.from()
            && !chief_tidies(&roster, self.from(), task, owner)
        {
            return Ok(refused(
                403,
                "that thread is not yours to close — only the bot that opened it, its own bot, or (for a thread a bot opened) a Chief of Staff can",
            ));
        }
        if thread == self.here() {
            return Ok(refused(
                400,
                "you cannot close the thread you are speaking in — finish your turn instead",
            ));
        }
        let title = title_of(task);
        let rows = self.live()?;
        let (mut awaiting, mut direct) = (false, false);
        for row in rows.iter().filter(|row| thread_of(row) == thread) {
            awaiting |= text(row, "status") == "needs_input";
            direct |= !row["assignee"]["destination"]["groupId"].is_string();
        }
        if awaiting {
            return Ok(refused(
                409,
                format!(
                    "#{title} is waiting on the person's answer to its question — it continues once they reply there, so leave it open"
                ),
            ));
        }
        if direct || self.turns.dispatch.engaged(thread) || self.has_queue(owner, thread)? {
            return Ok(refused(
                409,
                format!(
                    "#{title} is still running — wait for it to finish (list_threads), or the person can stop it from the app"
                ),
            ));
        }
        let pinned = task["pinned"] == true;
        let was_archived = task["archivedAt"].is_number();
        let archive_now = archive && !was_archived && !pinned;
        let owner_name = stored.bot(owner).map_or("", name_of);
        let mut answer = json!({
            "closed": true, "threadId": thread, "title": title, "botName": owner_name,
        });
        let at = (owner, thread);
        if task["closedBy"].is_object() {
            if archive_now {
                self.archive(at, now())?;
            }
            answer["alreadyClosed"] = json!(true);
            answer["closedBy"] = task["closedBy"]["name"].clone();
        } else {
            let Some(from) = bot_of(self.reads, self.from()) else {
                return Ok(refused(404, "your bot is gone"));
            };
            self.say_closed(&from, at)?;
            if task["unread"] == true {
                bot_own::mark_read(
                    &self.reads.app.workspace,
                    &self.turns.writes.cloud(),
                    self.lease,
                    at,
                )?;
            }
            let closed_at = now();
            let mut fields = Map::new();
            fields.insert(
                "closedBy".into(),
                json!({"botId": self.from(), "name": name_of(&from), "at": closed_at}),
            );
            self.change(at, fields)?;
            if archive_now {
                self.archive(at, closed_at)?;
            }
        }
        answer["archived"] = json!(archive_now || was_archived);
        if archive_now {
            answer["archivedNow"] = json!(true);
        }
        if archive && pinned {
            answer["pinned"] = json!(true);
        }
        Ok((200, answer))
    }

    fn say_closed(&self, from: &Value, (owner, thread): (&str, &str)) -> io::Result<()> {
        let language = line_language::of(self.lease.directory());
        let words = server_line(language.as_deref(), "server.teammates.closedBy")
            .replace("{bot}", name_of(from));
        let row = self.turns.writes.writable.messages.append_activity(
            self.lease,
            thread,
            json!({
                "kind": "activity", "from": sender_of(from), "tool": {"name": words, "ok": true},
            }),
        )?;
        let target = TurnTarget {
            bot_id: owner.to_owned(),
            thread: thread.to_owned(),
        };
        publish_row(
            &self.turns.writes,
            &target,
            &mut self
                .reads
                .app
                .workspace
                .state
                .lock()
                .expect("workspace lock"),
            "message",
            &row,
            &row,
        );
        Ok(())
    }
}

/// A time as the store writes it: whole milliseconds without a decimal point.
fn number(at: f64) -> Value {
    if at.fract() == 0.0 && at.abs() < 9_007_199_254_740_992.0 {
        json!(at as i64)
    } else {
        json!(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_thread_needs_a_one_line_title_and_a_message() {
        let read = |body: Value| opening(&body).map(|opening| opening.title);
        assert_eq!(read(json!({"title": " A ", "message": "m"})).unwrap(), "A");
        for (body, why) in [
            (json!({"title": "A"}), "title and message are required"),
            (
                json!({"title": "x".repeat(81), "message": "m"}),
                "title must be at most 80 characters",
            ),
            (
                json!({"title": "a\nb", "message": "m"}),
                "title must fit on one line",
            ),
        ] {
            assert_eq!(read(body).unwrap_err(), refused(400, why));
        }
    }

    #[test]
    fn a_folder_is_found_by_id_or_name_on_the_teammate() {
        let bot = json!({"name": "Bo", "projects": [{"id": "p", "name": " Ops "}]});
        assert_eq!(folder_of(&bot, "p").unwrap().as_deref(), Some("p"));
        assert_eq!(folder_of(&bot, "ops").unwrap().as_deref(), Some("p"));
        assert_eq!(folder_of(&bot, "").unwrap(), None);
        assert_eq!(folder_of(&bot, "x").unwrap_err().0, 400);
    }

    fn roster(bots: Vec<Value>) -> Roster {
        Roster {
            bots,
            coordination: Value::Null,
            elsewhere: false,
            on_computer: false,
        }
    }

    fn bot(id: &str, tasks: Value) -> Value {
        json!({"id": id, "name": id.to_uppercase(), "tasks": tasks})
    }

    fn ids(rows: &[Listed<'_>]) -> Vec<String> {
        rows.iter()
            .map(|one| one.task["threadId"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn a_bot_lists_its_own_threads_and_only_those_it_opened_on_a_teammate() {
        let stored = Stored(vec![
            bot(
                "a",
                json!([
                    {"threadId": "a1", "createdAt": 10},
                    {"threadId": "a2", "createdAt": 5, "openedBy": {"botId": "b", "at": 30}},
                    {"threadId": "api", "createdAt": 90, "botApi": true},
                ]),
            ),
            bot(
                "b",
                json!([
                    {"threadId": "private", "createdAt": 99},
                    {"threadId": "mine", "createdAt": 1, "openedBy": {"botId": "a", "at": 20}},
                    {"threadId": "theirs", "createdAt": 1, "openedBy": {"botId": "c", "name": "C", "at": 40}},
                    {"threadId": "secret", "createdAt": 1, "botApi": true, "openedBy": {"botId": "a", "at": 50}},
                ]),
            ),
        ]);
        let plain = roster(stored.0.clone());
        let rows = visible(&stored, &plain, "a", &["b".to_owned()]);
        assert_eq!(ids(&rows), ["a2", "mine", "a1"]);
        assert!(rows.iter().all(|one| one.opened_by.is_none()));
        assert_eq!(ids(&visible(&stored, &plain, "a", &[])), ["a2", "a1"]);
    }

    #[test]
    fn a_chief_tidies_threads_its_bots_opened_but_never_an_automation_run() {
        let bots = vec![
            json!({"id": "chief", "name": "Chief", "chiefOfStaff": true}),
            json!({"id": "b", "name": "B"}),
            json!({"id": "c", "name": "C"}),
        ];
        let roster = roster(bots);
        let opened = json!({"threadId": "t", "openedBy": {"botId": "c"}});
        assert!(chief_tidies(&roster, "chief", &opened, "b"));
        assert!(!chief_tidies(&roster, "b", &opened, "c"));
        let run = json!({"threadId": "t", "routineRunId": "r", "openedBy": {"botId": "c"}});
        assert!(!chief_tidies(&roster, "chief", &run, "b"));
        assert!(!chief_tidies(
            &roster,
            "chief",
            &json!({"threadId": "t"}),
            "b"
        ));
        let gone = json!({"threadId": "t", "openedBy": {"botId": "deleted"}});
        assert!(!chief_tidies(&roster, "chief", &gone, "b"));
    }

    #[test]
    fn a_page_past_the_end_is_empty_and_the_last_one_short() {
        let rows: Vec<usize> = (0..THREADS_PAGE + 3).collect();
        assert_eq!(page_of(rows.clone(), 1).len(), THREADS_PAGE);
        assert_eq!(
            page_of(rows.clone(), 2),
            [THREADS_PAGE, THREADS_PAGE + 1, THREADS_PAGE + 2]
        );
        assert!(page_of(rows.clone(), 3).is_empty());
        assert!(page_of(rows, 9_007_199_254_740_991).is_empty());
    }

    #[test]
    fn a_folder_is_found_by_id_first_then_by_a_name_only_one_has() {
        let folders = [
            json!({"id": "1", "name": "Work"}),
            json!({"id": "2", "name": "Home"}),
            json!({"id": "3", "name": "home"}),
            json!({"id": "4", "name": "1"}),
        ];
        let id = |wanted: &str| {
            wanted_folder(&folders, wanted).map(|one| one.map(|one| one["id"].clone()))
        };
        assert_eq!(id("1").unwrap(), Some(json!("1")));
        assert_eq!(id("WORK").unwrap(), Some(json!("1")));
        assert_eq!(id("").unwrap(), None);
        assert_eq!(id("home").unwrap_err().0, 409);
        assert_eq!(id("none").unwrap_err().0, 404);
    }

    #[test]
    fn live_rows_say_what_a_thread_waits_on() {
        let row = |id: &str, bot: &str, thread: &str, status: &str, group: Option<&str>| {
            let mut row = json!({
                "id": id, "status": status,
                "assignee": {"botId": bot, "destination": {"threadId": thread}},
            });
            if let Some(group) = group {
                row["assignee"]["destination"]["groupId"] = json!(group);
            }
            row.as_object().unwrap().clone()
        };
        let page = HashSet::from([("b".to_owned(), "t".to_owned())]);
        let found = Activity::of(
            vec![
                row("1", "b", "t", "queued", None),
                row("2", "b", "t", "queued", None),
                row("3", "c", "t", "queued", None),
                row("4", "b", "asks", "needs_input", None),
                row("5", "b", "room", "queued", Some("g")),
            ],
            &page,
        );
        assert_eq!(found.queued.len(), 1);
        assert_eq!(found.queued[&("b".to_owned(), "t".to_owned())]["id"], "1");
        assert!(found.awaiting.contains("asks"));
        assert!(found.direct.contains("t") && !found.direct.contains("room"));
    }

    #[test]
    fn a_body_field_of_another_type_is_not_read_as_left_out() {
        let body = json!({"a": null, "b": "x", "c": 1});
        assert_eq!(optional(&body, "a"), Ok(None));
        assert_eq!(optional(&body, "missing"), Ok(None));
        assert_eq!(optional(&body, "b"), Ok(Some("x")));
        assert_eq!(optional(&body, "c"), Err(()));
    }
}
