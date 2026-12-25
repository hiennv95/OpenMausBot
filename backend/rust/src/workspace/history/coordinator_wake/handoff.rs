//! A bot's `coordinate_bots` between two direct bots of this place: the hand-off is recorded, its work thread opened,
//! the teammate's turn run there and its result written back where the asker reads it (pinned Node server/index.ts
//! `coordinateHere` and the coordinator host's `run` and `report`).
use super::evidence::evidence;
use super::{Coordinator, Turns, ended, held, text, thread_of};
use crate::desktop::FixturePeer;
use crate::workspace::bot_files::ledger::{Node, Place};
use crate::workspace::claude_dispatch::{Began, SendOrigin, publish_row};
use crate::workspace::history::{Reads, records};
use crate::workspace::turn_target::TurnTarget;
use crate::workspace::turn_text::TurnText;
use crate::workspace::writable::{publish_thread_activity_read_state, task_create};
use omb_backend::bot_link::run;
use omb_backend::harness_mcp::coordinate::{Call, result_message};
use omb_backend::harness_mcp::{Calling, live_block};
use omb_backend::registry::BotReadChange;
use omb_backend::runtime_record::envelope::{
    EnvelopeNames, clip_line, compose_envelope, quote_in_note,
};
use omb_backend::runtime_record::{
    Address, BeginTurn, Enqueue, Filter, Opener, Rec, Turn, TurnEnd,
};
use omb_backend::template_privacy::redact_credentials;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;

const QUOTE: usize = 400;
const RESULT_CHARS: usize = 2_000;
pub(super) const THREADS_OPENED_PER_TURN: u32 = 5;

/// A turn that is running here: its generation, its turn and the record row its hand-offs hang from.
pub(super) struct Root {
    pub(super) generation: String,
    pub(super) turn: String,
    pub(super) node: String,
    /// The hand-offs this turn has sent.
    pub(super) sent: HashSet<String>,
    /// When the turn began, in milliseconds.
    pub(super) started: u64,
    /// A hand-off's own turn, or an asker's turn resumed with results: its files are named by their bytes.
    pub(super) coordinated: bool,
    /// What the turn attached to its chat.
    pub(super) attached: u32,
    /// The threads this turn opened on teammates.
    pub(super) opened: u32,
    /// What the turn did with rooms.
    pub(super) rooms: super::rooms::Counts,
}

fn refused(error: impl Into<String>) -> (u16, Value) {
    (409, json!({"error": error.into()}))
}

fn not_ported(what: &str) -> (u16, Value) {
    refused(format!(
        "not ported to the Rust backend: coordinate_bots {what}"
    ))
}

pub(super) fn bot_of(reads: &Reads, id: &str) -> Option<Value> {
    let state = reads.app.workspace.state.lock().expect("workspace lock");
    state.snapshot["bots"]
        .as_array()?
        .iter()
        .find(|bot| bot["id"] == id)
        .cloned()
}

/// `sharedProjectFolder` of pinned Node server/bot-cwd.ts: a conversation's folder that still exists and lies outside the data
/// directory, as the folder a teammate may be sent to; a link is shared as the folder it led to when checked.
fn shared_project_folder(cwd: &str, data_dir: &std::path::Path) -> Option<String> {
    let path = std::path::Path::new(cwd);
    if !path.is_absolute() || !path.is_dir() {
        return None;
    }
    let real = path.canonicalize().ok()?;
    let root = data_dir.canonicalize().ok()?;
    if path.starts_with(&root) || real.starts_with(&root) {
        return None;
    }
    if std::fs::symlink_metadata(path).ok()?.is_symlink() {
        real.to_str().map(str::to_owned)
    } else {
        Some(cwd.to_owned())
    }
}

pub(super) fn name_of(bot: &Value) -> &str {
    bot["name"].as_str().unwrap_or("Teammate")
}

pub(super) fn sender_of(bot: &Value) -> Value {
    json!({"botId": bot["id"], "name": bot["name"], "color": bot["color"]})
}

fn rows_since(reads: &Reads, thread: &str, since: u64) -> Vec<Value> {
    let Ok(mut guard) = reads.history.database() else {
        return Vec::new();
    };
    let Some(db) = guard.as_mut() else {
        return Vec::new();
    };
    let Ok(mut query) = db
        .prepare("SELECT json FROM messages WHERE thread_id = ?1 AND at >= ?2 ORDER BY at, rowid")
    else {
        return Vec::new();
    };
    let Ok(rows) = query.query_map((thread, since as i64), |row| row.get::<_, String>(0)) else {
        return Vec::new();
    };
    rows.flatten()
        .filter_map(|json| serde_json::from_str(&json).ok())
        .collect()
}

fn newest(reads: &Reads, bot: &Value) -> u64 {
    let Ok(mut guard) = reads.history.database() else {
        return 0;
    };
    let Some(db) = guard.as_mut() else {
        return 0;
    };
    bot["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|task| {
            let last = task["threadId"].as_str().and_then(|thread| {
                db.query_row(
                    "SELECT max(at) FROM messages WHERE thread_id = ?1",
                    [thread],
                    |row| row.get::<_, Option<i64>>(0),
                )
                .ok()
                .flatten()
            });
            last.map_or_else(|| task["createdAt"].as_u64().unwrap_or(0), |at| at as u64)
        })
        .max()
        .unwrap_or(0)
}

impl Coordinator {
    /// A turn's capabilities are issued: a person's turn begins its root row, and every turn is remembered under the
    /// row its hand-offs hang from.
    pub(super) async fn began(self: Arc<Self>, began: Began) {
        let (Some(reads), Some(turns)) = (self.reads(), held(&self.turns).clone()) else {
            return;
        };
        let lease = reads.lease.clone().lock_owned().await;
        let this = self.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let node = this.with_runtime(&reads, &lease, &turns.dispatch, |runtime| {
                let live = runtime.store().all(&Filter {
                    non_terminal: true,
                    assignee_thread_id: Some(began.thread.clone()),
                    ..Filter::default()
                })?;
                if let Some(row) = live.iter().find(|row| text(row, "status") == "running") {
                    return Ok((text(row, "id").to_owned(), true));
                }
                let bot = bot_of(&reads, &began.bot);
                let level = bot
                    .as_ref()
                    .and_then(|bot| bot["approvalMode"].as_str())
                    .unwrap_or("ask")
                    .to_owned();
                let chief = bot.as_ref().is_some_and(|bot| bot["chiefOfStaff"] == true);
                runtime.begin_turn(BeginTurn {
                    id: began.generation.clone(),
                    address: Address {
                        bot_id: began.bot.clone(),
                        thread_id: began.thread.clone(),
                        group_id: None,
                    },
                    brief: began.brief.clone(),
                    level,
                    opener: Opener {
                        origin: json!({
                            "kind": "person", "source": "chat", "ref": began.thread,
                            "quote": quote_in_note(&began.brief, QUOTE),
                        }),
                        requester: json!({
                            "kind": "person", "botId": began.bot,
                            "threadId": began.thread, "chief": chief,
                        }),
                    },
                    goal_run_id: None,
                })?;
                Ok((began.generation.clone(), false))
            });
            match node {
                Ok((node, coordinated)) => {
                    held(&this.roots).insert(
                        began.thread.clone(),
                        Root {
                            generation: began.generation.clone(),
                            turn: began.turn.clone(),
                            node,
                            sent: HashSet::new(),
                            started: crate::workspace::now_ms().unwrap_or(0),
                            coordinated,
                            attached: 0,
                            opened: 0,
                            rooms: Default::default(),
                        },
                    );
                }
                Err(cause) => eprintln!("coordinator: a turn's root could not begin: {cause}"),
            }
        })
        .await;
    }

    /// The evidence a turn left in its conversation since its row started.
    pub(super) fn left(
        &self,
        reads: &Reads,
        runtime: &omb_backend::runtime_record::Runtime,
        id: &str,
    ) -> Value {
        let row = runtime.store().get(id).ok().flatten();
        let Some(row) = row else {
            return json!({"toolCalls": 0, "okToolCalls": 0, "errors": []});
        };
        let since = ["startedAt", "createdAt"]
            .iter()
            .find_map(|key| row.get(*key).and_then(Value::as_u64))
            .unwrap_or(0);
        evidence(&rows_since(reads, thread_of(&row), since))
    }

    /// A bot hands work to teammates of this place: each gets its work thread, a hand-off row and, once a turn is free,
    /// a turn of its own.
    pub(in crate::workspace) async fn coordinate(
        self: &Arc<Self>,
        calling: Calling,
        call: Call,
        targets: Vec<String>,
    ) -> (u16, Value) {
        let (Some(reads), Some(turns)) = (self.reads(), held(&self.turns).clone()) else {
            return refused("The workspace is closing, so nothing was sent");
        };
        let lease = reads.lease.clone().lock_owned().await;
        let this = self.clone();
        let answered = tokio::task::spawn_blocking(move || {
            let mut lease = lease;
            this.send(&reads, &turns, &mut lease, &calling, &call, &targets)
        })
        .await
        .unwrap_or_else(|_| refused("The hand-off could not be recorded"));
        for receipt in answered.1["receipts"].as_array().into_iter().flatten() {
            if let Some(id) = receipt["requestId"].as_str() {
                self.watch_queued(id.to_owned());
            }
        }
        answered
    }

    fn send(
        &self,
        reads: &Reads,
        turns: &Turns,
        lease: &mut WorkspaceLease,
        calling: &Calling,
        call: &Call,
        targets: &[String],
    ) -> (u16, Value) {
        if call.answers.is_some() {
            return not_ported("with answers");
        }
        let Some(sender) = bot_of(reads, &calling.bot_id) else {
            return refused("The addressed agent no longer exists");
        };
        if sender["approvalMode"] != "ask" {
            return not_ported(
                "from a bot that is not at the Ask level: while upstream issue 9726 is open this backend always asks before running commands",
            );
        }
        let (parent, turn) = {
            let roots = held(&self.roots);
            match roots.get(&calling.thread_id) {
                Some(root) if root.generation == calling.generation => {
                    (root.node.clone(), root.turn.clone())
                }
                _ => return not_ported("from a turn this server did not begin"),
            }
        };
        let opened = held(&self.roots)
            .get(&calling.thread_id)
            .map_or(0, |root| root.opened);
        if call.thread == "new" && opened >= THREADS_OPENED_PER_TURN {
            return (
                429,
                json!({"error": format!(
                    "You have already opened {THREADS_OPENED_PER_TURN} threads this turn, which is the limit. Do not retry — finish your turn and tell the person which threads you still wanted to open, so they can open them or ask you again."
                )}),
            );
        }
        let fan_out = (targets.len() > 1).then(|| uuid::Uuid::new_v4().to_string());
        let mut receipts = Vec::new();
        let mut failures = Vec::new();
        for target in targets {
            match self.send_one(
                reads,
                turns,
                lease,
                (calling, call, fan_out.as_deref()),
                (&sender, &parent, &turn),
                target,
            ) {
                Ok(receipt) => receipts.push(receipt),
                Err(words) => {
                    let name = bot_of(reads, target).map(|bot| name_of(&bot).to_owned());
                    let mut receipt =
                        json!({"botId": target, "outcome": "failed", "detail": words});
                    if let Some(name) = name {
                        receipt["botName"] = json!(name);
                    }
                    failures.push(words);
                    receipts.push(receipt);
                }
            }
        }
        let sent = failures.len() < receipts.len();
        if !sent {
            return (409, json!({"error": failures.join("; ")}));
        }
        let outcomes: Vec<&str> = receipts
            .iter()
            .map(|receipt| receipt["outcome"].as_str().unwrap_or(""))
            .collect();
        let message = result_message(
            if call.resume { "resume" } else { "none" },
            false,
            &outcomes,
        );
        (200, json!({"receipts": receipts, "message": message}))
    }

    fn send_one(
        &self,
        reads: &Reads,
        turns: &Turns,
        lease: &mut WorkspaceLease,
        (calling, call, fan_out): (&Calling, &Call, Option<&str>),
        (sender, parent, turn): (&Value, &str, &str),
        target: &str,
    ) -> Result<Value, String> {
        let Some(recipient) = bot_of(reads, target).filter(|bot| bot["hidden"] != true) else {
            return Err("The recipient no longer exists".to_owned());
        };
        match crate::workspace::turn_target::handoff_hold_message(
            &reads.app.workspace,
            lease,
            target,
        ) {
            Ok(Some(words)) => return Err(words),
            Ok(None) => {}
            Err(_) => return Err(super::UNREADABLE.to_owned()),
        }
        if recipient["approvalMode"] != "ask" {
            return Err("not ported to the Rust backend: coordinate_bots to a bot that is not at the Ask level: while upstream issue 9726 is open this backend always asks before running commands".to_owned());
        }
        let folder = (call.in_my_folder != Some(false))
            .then(|| {
                sender["tasks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|task| task["threadId"] == calling.thread_id.as_str())
                    .and_then(|task| task["cwd"].as_str())
                    .and_then(|cwd| shared_project_folder(cwd, lease.directory()))
            })
            .flatten();
        let opened_here = |task: &&Value| {
            let opened = &task["openedBy"];
            opened["kind"] == "work"
                && opened["botId"] == calling.bot_id.as_str()
                && opened["threadId"] == calling.thread_id.as_str()
                && opened["roomLane"] != true
        };
        let tasks: Vec<&Value> = recipient["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(opened_here)
            .filter(|task| !task["archivedAt"].is_number() || archived_on_result(task))
            .collect();
        let existing = match tasks.first().filter(|_| call.thread == "standing") {
            Some(standing) => {
                let beside = self.beside_busy(
                    reads,
                    turns,
                    lease,
                    (calling, parent, target),
                    &tasks,
                    &recipient,
                )?;
                let chosen = beside.unwrap_or(Some(*standing));
                chosen
                    .and_then(|task| task["threadId"].as_str())
                    .map(str::to_owned)
            }
            None => None,
        };
        let existing = match call.thread.as_str() {
            "standing" => existing,
            "new" => None,
            named => {
                self.named_thread(
                    reads,
                    lease,
                    turns,
                    call,
                    (parent, target),
                    (calling, &recipient),
                )?;
                Some(named.to_owned())
            }
        };
        let fresh_title = if call.thread == "new" {
            opened_title(call, name_of(sender))
        } else {
            run::thread_title(name_of(sender))
        };
        let now = crate::workspace::now_ms().unwrap_or(0);
        let fresh = existing.is_none().then(|| uuid::Uuid::new_v4().to_string());
        let fresh_thread = fresh.is_some();
        let thread = existing.or_else(|| fresh.clone()).unwrap_or_default();
        let planned = fresh.as_deref().map(|thread| (target, thread));
        let queued = reads.app.workspace.records.with_planned(
            reads,
            lease,
            &turns.dispatch,
            planned,
            |runtime| {
                Ok(runtime.enqueue(Enqueue {
                    source: Address {
                        bot_id: calling.bot_id.clone(),
                        thread_id: calling.thread_id.clone(),
                        group_id: None,
                    },
                    generation: parent.to_owned(),
                    target: Address {
                        bot_id: target.to_owned(),
                        thread_id: thread.clone(),
                        group_id: None,
                    },
                    text: call.message.clone(),
                    mode: mode_of(call).to_owned(),
                    reply: Some(if call.resume { "resume" } else { "none" }.to_owned()),
                    standing: call.thread != "new",
                    done_when: call.done_when.clone(),
                    own_level: "ask".to_owned(),
                    rework: call.rework,
                    fan_out: fan_out.map(str::to_owned),
                    own_thread: false,
                }))
            },
        );
        let queued = match queued {
            Ok(Ok(queued)) => queued,
            Ok(Err(refusal)) => return Err(refusal.0),
            Err(cause) => return Err(cause.to_string()),
        };
        if let Some(planned) = fresh.filter(|_| !queued.duplicate) {
            let response = task_create::persist(
                &turns.writes,
                lease,
                target,
                task_create::NewTask {
                    title: fresh_title.clone(),
                    select: false,
                    approval: None,
                    send_id: None,
                    cwd: folder.map(Value::String),
                    project: call.project.as_deref().map(|id| json!(id)),
                    quiet: false,
                    start: None,
                    device: None,
                    opened_by: Some(opened_by(calling, name_of(sender), call, now)),
                    thread_id: Some(planned),
                },
            );
            if !response.status().is_success() {
                const GONE: &str = "The recipient no longer exists";
                let id = text(&queued.node, "id");
                self.with_runtime(reads, lease, &turns.dispatch, |runtime| {
                    runtime.interrupted(id, GONE)
                })
                .map_err(|cause| cause.to_string())?;
                return Err(GONE.to_owned());
            }
        }
        let thread = thread_of(&queued.node).to_owned();
        if !queued.duplicate && !call.rework && !fresh_thread {
            reopen_handed(
                &reads.app.workspace,
                &mut reads.app.workspace.state.lock().expect("workspace lock"),
                lease,
                turns.writes.writable.stored(),
                (target, &thread),
            );
        }
        let node = queued.node;
        let id = text(&node, "id").to_owned();
        let title = recipient["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|task| task["threadId"] == thread.as_str())
            .and_then(|task| task["title"].as_str())
            .map_or(fresh_title, str::to_owned);
        let finished = match text(&node, "status") {
            "completed" => Some(
                "it already finished and its result stands; send it with rework=true to run it again",
            ),
            "failed" => Some("it failed; send it with rework=true to retry"),
            "cancelled" => Some("it was cancelled; send it with rework=true to retry"),
            _ => None,
        };
        if queued.duplicate {
            return match finished {
                Some(words) => Err(format!("not sent again: {words}")),
                None => Ok(json!({
                    "botId": target, "botName": name_of(&recipient),
                    "outcome": if text(&node, "status") == "queued" { "queued" } else { "injected" },
                    "detail": format!("already sent: it is {} and {}",
                        if text(&node, "status") == "queued" { "queued" } else { "under way" },
                        if call.resume { "its result will resume you" } else { "nothing comes back from it" }),
                    "requestId": id, "threadId": thread,
                })),
            };
        }
        held(&self.children).insert(id.clone());
        if let Some(root) = held(&self.roots).get_mut(&calling.thread_id) {
            root.sent.insert(id.clone());
            if call.thread == "new" {
                root.opened += 1;
            }
        }
        if !call.passed.is_empty() {
            self.files.sent(
                &Place {
                    dir: lease.directory(),
                    now,
                },
                &id,
                (&calling.bot_id, name_of(sender)),
                &call.passed,
            );
        }
        let sent = self.hand_lines(
            reads,
            turns,
            lease,
            (sender, &recipient),
            (&calling.thread_id, &thread, &title, call, turn),
            &id,
        );
        if let Some(sent) = sent {
            self.track(lease, &id, (&calling.thread_id, &sent), (target, &thread));
        }
        let _ = self.with_runtime(reads, lease, &turns.dispatch, |runtime| {
            self.refresh_lines(reads, turns, lease, runtime);
            Ok(())
        });
        Ok(json!({
            "botId": target, "botName": name_of(&recipient), "outcome": "queued",
            "detail": format!("sent to \"{title}\"; it runs after anything still running there"),
            "requestId": id, "threadId": thread,
        }))
    }

    /// Pinned Node's `workThreadFor` for a thread named by its id: one this bot opened on the teammate, or, for a one-way
    /// notice, the one that handed it the work.
    fn named_thread(
        &self,
        reads: &Reads,
        lease: &WorkspaceLease,
        turns: &Turns,
        call: &Call,
        (parent, target): (&str, &str),
        (calling, recipient): (&Calling, &Value),
    ) -> Result<(), String> {
        let named = call.thread.as_str();
        let task = recipient["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|task| task["threadId"] == named);
        if task.is_some_and(|task| opened_by_caller(task, &calling.bot_id))
            || self.answers_asker(reads, lease, turns, call, (parent, target))
        {
            return Ok(());
        }
        if self.handed_from(reads, lease, turns, (parent, target), named) {
            return Err(format!(
                "\"{named}\" handed you work: answer it there with reply \"none\", a one-way notice; it cannot be given new work"
            ));
        }
        Err(format!(
            "\"{named}\" is not a thread you opened on {}: use a threadId one of your coordinate_bots receipts gave, or one list_threads shows on them",
            name_of(recipient)
        ))
    }

    /// Pinned Node's `answersTo`: the one other thread a send may name here. Work handed to this turn as a notice is
    /// answered, by a notice, in the thread that sent it.
    fn answers_asker(
        &self,
        reads: &Reads,
        lease: &WorkspaceLease,
        turns: &Turns,
        call: &Call,
        (node, target): (&str, &str),
    ) -> bool {
        !call.resume
            && !call.consult
            && self.handed_from(reads, lease, turns, (node, target), &call.thread)
    }

    /// Whether the work of row `node` came one way from `thread`, a conversation of `target` that is still open.
    fn handed_from(
        &self,
        reads: &Reads,
        lease: &WorkspaceLease,
        turns: &Turns,
        (node, target): (&str, &str),
        thread: &str,
    ) -> bool {
        let row = self.with_runtime(reads, lease, &turns.dispatch, |runtime| {
            runtime.store().get(node)
        });
        let Ok(Some(row)) = row else {
            return false;
        };
        row.get("reply").is_some_and(|reply| reply == "none")
            && row["assignee"]["destination"]["groupId"].is_null()
            && row["requester"]["botId"] == target
            && row["requester"]["threadId"] == thread
            && bot_of(reads, target).is_some_and(|bot| {
                bot["tasks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|task| task["threadId"] == thread && !task["archivedAt"].is_number())
            })
    }

    /// Pinned Node's `besideBusy`: where a send to a teammate's standing work thread runs. A thread holding work this turn
    /// already handed the teammate, or work this conversation still waits on, takes it. Otherwise, while a turn runs in the
    /// standing thread, another work thread of this conversation that holds no work takes it, or a new one is opened (`None`).
    fn beside_busy<'a>(
        &self,
        reads: &Reads,
        turns: &Turns,
        lease: &WorkspaceLease,
        (calling, parent, target): (&Calling, &str, &str),
        tasks: &[&'a Value],
        recipient: &Value,
    ) -> Result<Option<Option<&'a Value>>, String> {
        let engaged = |task: &Value| {
            task["threadId"]
                .as_str()
                .is_some_and(|thread| turns.dispatch.engaged(thread))
        };
        let standing = tasks[0];
        let sent = held(&self.roots)
            .get(&calling.thread_id)
            .map(|root| root.sent.clone())
            .unwrap_or_default();
        let (kept, active) = self
            .with_runtime(reads, lease, &turns.dispatch, |runtime| {
                let mut kept = HashSet::new();
                for child in runtime.store().children(parent)? {
                    if child["assignee"]["botId"] == target
                        && (sent.contains(text(&child, "id"))
                            || (!ended(&child) && text(&child, "reply") != "none"))
                    {
                        kept.insert(thread_of(&child).to_owned());
                    }
                }
                let active = runtime
                    .store()
                    .all(&Filter {
                        non_terminal: true,
                        ..Filter::default()
                    })?
                    .iter()
                    .filter(|row| row["assignee"]["botId"] == target)
                    .map(|row| thread_of(row).to_owned())
                    .collect::<HashSet<_>>();
                Ok((kept, active))
            })
            .map_err(|cause| cause.to_string())?;
        let thread = |task: &Value| task["threadId"].as_str().unwrap_or("").to_owned();
        if let Some(task) = tasks.iter().find(|task| kept.contains(&thread(task))) {
            return Ok(Some(Some(*task)));
        }
        if !engaged(standing) {
            return Ok(None);
        }
        let full = recipient["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|task| engaged(task))
            .count()
            >= records::bot_limit(recipient, records::thread_limit(lease.directory()));
        if full {
            return Ok(None);
        }
        Ok(Some(
            tasks
                .iter()
                .find(|task| !engaged(task) && !active.contains(&thread(task)))
                .copied(),
        ))
    }

    /// The line in the teammate's own conversation saying who asked it, and the row in the asker's saying it was sent.
    fn hand_lines(
        &self,
        reads: &Reads,
        turns: &Turns,
        lease: &WorkspaceLease,
        (sender, recipient): (&Value, &Value),
        (from_thread, thread, title, call, turn): (&str, &str, &str, &Call, &str),
        assignment: &str,
    ) -> Option<String> {
        let write = |bot: &Value, in_thread: &str, body: Value| -> Option<String> {
            let target = TurnTarget {
                bot_id: bot["id"].as_str().unwrap_or("").to_owned(),
                thread: in_thread.to_owned(),
            };
            match turns
                .writes
                .writable
                .messages
                .append_activity(lease, in_thread, body)
            {
                Ok(row) => {
                    publish_row(
                        &turns.writes,
                        &target,
                        &mut reads.app.workspace.state.lock().expect("workspace lock"),
                        "message",
                        &row,
                        &row,
                    );
                    row["id"].as_str().map(str::to_owned)
                }
                Err(cause) => {
                    eprintln!("coordinator: a hand-off line was not written: {cause}");
                    None
                }
            }
        };
        let sender_id = sender["id"].as_str().unwrap_or("");
        if let Some(main) = recipient["mainThreadId"]
            .as_str()
            .filter(|main| *main != thread)
        {
            let summary = run::summary(&call.message);
            let line = |count: u64, threads: Vec<String>| {
                let mut asked =
                    json!({"botId": sender_id, "name": name_of(sender), "threadIds": threads});
                let tool = if count > 1 {
                    json!({
                        "ok": true,
                        "name": format!("{} asked me {count} times: {summary}", name_of(sender)),
                        "nameCode": "chat.notice.askedMeTimes",
                        "nameParams": {"bot": name_of(sender), "count": count, "title": summary},
                    })
                } else {
                    json!({
                        "ok": true,
                        "name": format!("{} asked me: {summary}", name_of(sender)),
                        "nameCode": "chat.notice.askedMe",
                        "nameParams": {"bot": name_of(sender), "title": summary},
                    })
                };
                if count > 1 {
                    asked["count"] = json!(count);
                }
                json!({
                    "kind": "activity", "tool": tool,
                    "threadRef": {"botId": recipient["id"], "threadId": thread, "title": title},
                    "askedBy": asked,
                })
            };
            let target = TurnTarget {
                bot_id: recipient["id"].as_str().unwrap_or("").to_owned(),
                thread: main.to_owned(),
            };
            match turns.writes.writable.messages.append_asked_line(
                lease,
                (main, sender_id, thread),
                line,
            ) {
                Ok(Some((row, folded))) => publish_row(
                    &turns.writes,
                    &target,
                    &mut reads.app.workspace.state.lock().expect("workspace lock"),
                    if folded { "message.patch" } else { "message" },
                    &row,
                    &row,
                ),
                Ok(None) => {}
                Err(cause) => eprintln!("coordinator: a hand-off line was not written: {cause}"),
            }
        }
        let mut row = json!({
            "kind": "activity",
            "from": sender_of(sender),
            "tool": {"name": format!("Sent to {}", name_of(recipient)), "ok": true},
            "spawn": {"turnId": turn},
            "threadRef": {"botId": recipient["id"], "threadId": thread, "title": title},
        });
        if let Some(reason) = &call.reason {
            row["tool"]["output"] = json!(reason);
        }
        if let Some(done) = &call.done_when {
            row["doneWhen"] = json!(redact_credentials(done, &[]));
        }
        let chips = self.files.sent_with(lease.directory(), assignment);
        if !chips.is_empty() {
            row["attachments"] = json!(chips);
        }
        write(sender, from_thread, row)
    }
}

impl Coordinator {
    /// A hand-off that is due: its request is written in the teammate's work thread and its turn starts there.
    pub(super) async fn start_child(
        self: &Arc<Self>,
        reads: &Reads,
        turns: &Arc<Turns>,
        lease: tokio::sync::OwnedMutexGuard<WorkspaceLease>,
        turn: Turn,
    ) -> bool {
        held(&self.children).remove(&turn.id);
        let Ok(Some(row)) = self.with_runtime(reads, &lease, &turns.dispatch, |runtime| {
            runtime.store().get(&turn.id)
        }) else {
            drop(lease);
            self.settle(&turn.id, false, super::UNREADABLE, None).await;
            return false;
        };
        let parent = row.get("parentId").and_then(Value::as_str).and_then(|id| {
            self.with_runtime(reads, &lease, &turns.dispatch, |runtime| {
                runtime.store().get(id)
            })
            .ok()
            .flatten()
        });
        let bot_id = row["assignee"]["botId"].as_str().unwrap_or("").to_owned();
        let thread = thread_of(&row).to_owned();
        let bot = bot_of(reads, &bot_id).unwrap_or(Value::Null);
        let sender = parent
            .as_ref()
            .and_then(|parent| bot_of(reads, parent["assignee"]["botId"].as_str().unwrap_or("")))
            .unwrap_or(Value::Null);
        let envelope = compose_envelope(
            &row,
            &EnvelopeNames {
                requester: sender["name"].as_str(),
                ..EnvelopeNames::default()
            },
            parent.as_ref(),
        );
        let roster = crate::workspace::harness_roster::WorkspaceRoster {
            workspace: Arc::downgrade(&reads.app.workspace),
            directory: lease.directory().to_owned(),
        };
        let live = omb_backend::harness_mcp::RosterSource::roster(&roster)
            .and_then(|roster| {
                live_block(&roster, &bot_id, &|id| {
                    bot_of(reads, id).map_or(0, |bot| newest(reads, &bot))
                })
                .ok()
            })
            .unwrap_or_default();
        let mut request = json!({
            "kind": "text",
            "roomRequest": {"id": turn.id, "phase": "request"},
            "from": sender_of(&sender),
            "text": format!("@{} {}", name_of(&bot), text(&row, "brief")),
        });
        let chips = self.files.sent_with(lease.directory(), &turn.id);
        if !chips.is_empty() {
            request["attachments"] = json!(chips);
        }
        let node = Node::of(&row);
        let told = self
            .files
            .awaits(lease.directory(), &node, false, false, &[])
            .then(|| {
                let place = Place {
                    dir: lease.directory(),
                    now: crate::workspace::now_ms().unwrap_or(0),
                };
                self.files.for_turn(
                    &place,
                    &node,
                    false,
                    false,
                    &[],
                    works_in_own_folder(reads, &bot_id, &thread),
                )
            });
        let files = told
            .as_ref()
            .map(|told| told.text.clone())
            .filter(|words| !words.is_empty());
        let words = match (files, live.is_empty()) {
            (None, true) => envelope,
            (None, false) => format!("{envelope}\n\n{live}"),
            (Some(files), true) => format!("{envelope}\n\n{files}"),
            (Some(files), false) => format!("{envelope}\n\n{files}\n\n{live}"),
        };
        if let Some(told) = told {
            held(&self.told).insert(turn.id.clone(), told);
        }
        let failure = match Self::refusal(reads, &lease, &bot_id) {
            Some(words) => {
                self.request_line(reads, turns, &lease, (&bot_id, &thread), &request);
                drop(lease);
                held(&self.running).remove(&thread);
                self.settle_as(&turn.id, false, &format!("Error: {words}"), None, true)
                    .await;
                return false;
            }
            None => {
                held(&self.running).insert(thread.clone(), turn.id.clone());
                let response = turns.dispatch.clone().start(
                    turns.writes.clone(),
                    lease,
                    TurnTarget {
                        bot_id: bot_id.clone(),
                        thread: thread.clone(),
                    },
                    TurnText {
                        text: words,
                        context: None,
                        reply: None,
                        line: Some(Box::new(request)),
                    },
                    SendOrigin {
                        send_id: None,
                        follow_up: None,
                        peer: FixturePeer::Local,
                    },
                );
                (!response.status().is_success()
                    && response.status() != axum::http::StatusCode::ACCEPTED)
                    .then(|| super::NOT_RUN.to_owned())
            }
        };
        let Some(failure) = failure else {
            return true;
        };
        held(&self.running).remove(&thread);
        self.settle(&turn.id, false, &failure, Some((&bot_id, &thread)))
            .await;
        false
    }

    /// The request as the teammate's conversation shows it, for a turn that is refused before it starts.
    fn request_line(
        &self,
        reads: &Reads,
        turns: &Turns,
        lease: &WorkspaceLease,
        (bot, thread): (&str, &str),
        request: &Value,
    ) {
        let target = TurnTarget {
            bot_id: bot.to_owned(),
            thread: thread.to_owned(),
        };
        match turns
            .writes
            .writable
            .messages
            .append_activity(lease, thread, request.clone())
        {
            Ok(row) => publish_row(
                &turns.writes,
                &target,
                &mut reads.app.workspace.state.lock().expect("workspace lock"),
                "message",
                &row,
                &row,
            ),
            Err(cause) => eprintln!("coordinator: a request line was not written: {cause}"),
        }
    }

    /// What a teammate's result says in the conversation of the bot that asked (the coordinator host's `report`).
    pub(super) fn report(
        &self,
        reads: &Reads,
        turns: &Turns,
        lease: &WorkspaceLease,
        child: &Rec,
        parent: &Rec,
    ) {
        let status = text(child, "status");
        if !matches!(status, "completed" | "failed" | "cancelled") {
            return;
        }
        if text(child, "mode") == "notify" {
            if status != "completed" {
                self.send_failed(reads, turns, lease, child);
            }
            return;
        }
        let Some(bot) = bot_of(reads, child["assignee"]["botId"].as_str().unwrap_or("")) else {
            return;
        };
        let result = text(child, "result");
        let name = name_of(&bot);
        let first: String = result
            .split('\n')
            .next()
            .unwrap_or("")
            .chars()
            .take(180)
            .collect();
        let words = match status {
            "completed" => format!("{name} replied"),
            "failed" => format!("{name} — failed: {first}"),
            _ => format!("{name} — cancelled: {first}"),
        };
        let thread = thread_of(child);
        let title = bot["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|task| task["threadId"] == thread)
            .and_then(|task| task["title"].as_str())
            .unwrap_or("Teammate work");
        let mut tool = json!({"name": words, "ok": status == "completed"});
        if status == "completed" && !result.trim().is_empty() {
            let clean = redact_credentials(result.trim(), &[]);
            tool["output"] = json!(clean.chars().take(RESULT_CHARS).collect::<String>());
        }
        let in_thread = thread_of(parent);
        let target = TurnTarget {
            bot_id: parent["assignee"]["botId"]
                .as_str()
                .unwrap_or("")
                .to_owned(),
            thread: in_thread.to_owned(),
        };
        let mut body = json!({
            "kind": "activity",
            "roomRequest": {"id": text(child, "id"), "phase": "result"},
            "from": sender_of(&bot),
            "tool": tool,
            "threadRef": {"botId": bot["id"], "threadId": thread, "title": title},
        });
        let withheld = reads
            .app
            .workspace
            .records
            .withheld(child, parent)
            .is_some();
        let chips = self
            .files
            .returned_with(lease.directory(), &Node::of(child), withheld);
        if !chips.is_empty() {
            body["attachments"] = json!(chips);
        }
        match turns
            .writes
            .writable
            .messages
            .append_activity(lease, in_thread, body)
        {
            Ok(row) => publish_row(
                &turns.writes,
                &target,
                &mut reads.app.workspace.state.lock().expect("workspace lock"),
                "message",
                &row,
                &row,
            ),
            Err(cause) => eprintln!("coordinator: a result was not written: {cause}"),
        }
        if parent.get("parentId").is_none() && text(parent, "reply") != "poll" {
            let mut state = reads.app.workspace.state.lock().expect("workspace lock");
            publish_thread_activity_read_state(
                &reads.app.workspace,
                &mut state,
                lease,
                &target.bot_id,
                in_thread,
                BotReadChange::ReplyFinished,
                Some(&turns.writes.writable),
            );
        }
    }

    /// A notice that failed says so in the thread it ran in; nothing goes back to its sender.
    fn send_failed(&self, reads: &Reads, turns: &Turns, lease: &WorkspaceLease, child: &Rec) {
        let bot = child["assignee"]["botId"].as_str().unwrap_or("");
        let thread = thread_of(child);
        let detail: Vec<u16> = text(child, "result")
            .split('\n')
            .next()
            .unwrap_or("")
            .encode_utf16()
            .take(180)
            .collect();
        let mut tool = json!({
            "name": format!("Send failed — {}", String::from_utf16_lossy(&detail)),
            "ok": false,
        });
        tool["handoffId"] = json!(text(child, "id"));
        self.request_line(
            reads,
            turns,
            lease,
            (bot, thread),
            &json!({"kind": "activity", "tool": tool}),
        );
    }

    /// A person's turn ended: its root row ends with what the turn left.
    pub(super) async fn end_root(
        self: &Arc<Self>,
        root: Root,
        ended: crate::workspace::claude_dispatch::Ended,
    ) {
        let (Some(reads), Some(turns)) = (self.reads(), held(&self.turns).clone()) else {
            return;
        };
        let lease = reads.lease.clone().lock_owned().await;
        let this = self.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let (ok, words) = if ended.stopped {
                (false, super::STOPPED.to_owned())
            } else {
                (ended.ok, ended.text)
            };
            let result = this.with_runtime(&reads, &lease, &turns.dispatch, |runtime| {
                let evidence = this.left(&reads, runtime, &root.node);
                runtime.end_turn(
                    &root.node,
                    &TurnEnd {
                        ok,
                        text: words,
                        stalled: false,
                        evidence: Some(evidence),
                    },
                )
            });
            if let Err(cause) = result {
                eprintln!("coordinator: a turn's root could not end: {cause}");
            }
        })
        .await;
    }
}

/// Where one hand-off shows its state: the asker's "Sent to" row and the teammate's work thread.
pub(super) struct Tracked {
    thread: String,
    message: String,
    work_thread: String,
    work_bot: String,
    state: Option<(&'static str, u64)>,
}

const LINES_FILE: &str = "handoff-lines.json";

impl Coordinator {
    /// The hand-offs a process before this one left showing a state: they are looked at again with the record.
    pub(super) fn load_lines(&self, lease: &WorkspaceLease) {
        #[derive(serde::Deserialize)]
        struct Saved {
            lines: Vec<SavedLine>,
        }
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct SavedLine {
            id: String,
            thread_id: String,
            message_id: String,
            work_thread_id: String,
            work_bot_id: String,
        }
        let Ok(bytes) = std::fs::read(lease.directory().join(LINES_FILE)) else {
            return;
        };
        let Ok(saved) = omb_backend::json_input::from_slice::<Saved>(&bytes) else {
            return;
        };
        let mut lines = held(&self.lines);
        for line in saved.lines {
            lines.entry(line.id).or_insert(Tracked {
                thread: line.thread_id,
                message: line.message_id,
                work_thread: line.work_thread_id,
                work_bot: line.work_bot_id,
                state: None,
            });
        }
    }

    fn save_lines(&self, lease: &WorkspaceLease) {
        let lines: Vec<Value> = held(&self.lines)
            .iter()
            .map(|(id, row)| {
                json!({
                    "id": id, "threadId": row.thread, "messageId": row.message,
                    "workThreadId": row.work_thread, "workBotId": row.work_bot,
                })
            })
            .collect();
        let file = lease.directory().join(LINES_FILE);
        let temporary = file.with_extension("json.tmp");
        let saved = serde_json::to_vec(&json!({"version": 1, "lines": lines}))
            .map_err(std::io::Error::from)
            .and_then(|bytes| std::fs::write(&temporary, bytes))
            .and_then(|()| std::fs::rename(&temporary, &file));
        if let Err(cause) = saved {
            eprintln!("coordinator: the hand-off lines were not saved: {cause}");
        }
    }

    /// Changes a bot's task row the way the server's own bookkeeping does and tells those who watch it.
    pub(super) fn change_task(
        &self,
        reads: &Reads,
        turns: &Turns,
        lease: &WorkspaceLease,
        (bot, thread): (&str, &str),
        fields: serde_json::Map<String, Value>,
        stored: bool,
    ) {
        if stored
            && let Err(cause) = omb_backend::registry::patch_bot_thread(lease, bot, thread, &fields)
        {
            eprintln!("coordinator: a task was not saved: {cause}");
            return;
        }
        if let Some(mut stored) = turns.writes.writable.stored() {
            stored.set_task_fields(bot, thread, &fields);
        }
        let workspace = &reads.app.workspace;
        let mut state = workspace.state.lock().expect("workspace lock");
        edit_task(workspace, &mut state, (bot, thread), fields);
    }

    fn track(
        &self,
        lease: &WorkspaceLease,
        id: &str,
        (thread, message): (&str, &str),
        (work_bot, work_thread): (&str, &str),
    ) {
        held(&self.lines).insert(
            id.to_owned(),
            Tracked {
                thread: thread.to_owned(),
                message: message.to_owned(),
                work_thread: work_thread.to_owned(),
                work_bot: work_bot.to_owned(),
                state: None,
            },
        );
        self.save_lines(lease);
    }

    /// Looks again at each tracked hand-off's record and shows a new state where it is shown.
    pub(super) fn refresh_lines(
        &self,
        reads: &Reads,
        turns: &Turns,
        lease: &WorkspaceLease,
        runtime: &omb_backend::runtime_record::Runtime,
    ) {
        let ids: Vec<String> = held(&self.lines).keys().cloned().collect();
        let mut ended = false;
        for id in ids {
            let Ok(Some(row)) = runtime.store().get(&id) else {
                held(&self.lines).remove(&id);
                ended = true;
                continue;
            };
            let state = match text(&row, "status") {
                "queued" => "claimed",
                "completed" => "done",
                "failed" | "cancelled" => "failed",
                _ => "working",
            };
            let now = crate::workspace::now_ms().unwrap_or(0);
            let (tracked, at) = {
                let mut lines = held(&self.lines);
                let Some(tracked) = lines.get_mut(&id) else {
                    continue;
                };
                if tracked.state.is_some_and(|(shown, _)| shown == state) {
                    continue;
                }
                tracked.state = Some((state, now));
                (
                    (
                        tracked.thread.clone(),
                        tracked.message.clone(),
                        tracked.work_bot.clone(),
                        tracked.work_thread.clone(),
                    ),
                    now,
                )
            };
            let mut line = json!({"id": id, "state": state, "at": at});
            if state == "failed" {
                let why = [text(&row, "outcomeDetail"), text(&row, "result")]
                    .into_iter()
                    .find(|words| !words.is_empty())
                    .unwrap_or(if text(&row, "status") == "cancelled" {
                        "Cancelled"
                    } else {
                        "Failed"
                    });
                let why =
                    if text(&row, "status") == "cancelled" && text(&row, "outcome") == "stopped" {
                        "Stopped"
                    } else {
                        why
                    };
                line["why"] = json!(clip_line(why, 160));
            }
            let (thread, message, work_bot, work_thread) = tracked;
            match turns.writes.writable.messages.patch_row(
                lease,
                &thread,
                &message,
                json!({"handoff": line}),
            ) {
                Ok(Some(patched)) => {
                    let target = TurnTarget {
                        bot_id: bot_of_thread(reads, &thread).unwrap_or_default(),
                        thread: thread.clone(),
                    };
                    publish_row(
                        &turns.writes,
                        &target,
                        &mut reads.app.workspace.state.lock().expect("workspace lock"),
                        "message.patch",
                        &patched,
                        &patched,
                    );
                }
                Ok(None) => {}
                Err(cause) => eprintln!("coordinator: a hand-off line was not written: {cause}"),
            }
            let mut fields = serde_json::Map::new();
            fields.insert("handoff".into(), line);
            self.change_task(
                reads,
                turns,
                lease,
                (&work_bot, &work_thread),
                fields,
                false,
            );
            if state == "done" || state == "failed" {
                held(&self.lines).remove(&id);
                ended = true;
            }
        }
        if ended {
            self.save_lines(lease);
        }
    }

    /// The standing work thread closes once its result is reported, and goes to the archive when nothing there waits on
    /// the person (pinned Node `finishHandedThread`).
    pub(super) fn finish_work(
        &self,
        reads: &Reads,
        turns: &Turns,
        lease: &WorkspaceLease,
        child: &Rec,
        parent: &Rec,
        runtime: &omb_backend::runtime_record::Runtime,
    ) {
        if text(child, "status") != "completed" || text(child, "mode") == "notify" {
            return;
        }
        let bot = child["assignee"]["botId"].as_str().unwrap_or("");
        let thread = thread_of(child);
        if working(runtime, thread) {
            return;
        }
        let Some(task) = bot_of(reads, bot).and_then(|bot| {
            bot["tasks"].as_array().and_then(|tasks| {
                tasks
                    .iter()
                    .find(|task| task["threadId"] == thread)
                    .cloned()
            })
        }) else {
            return;
        };
        let opener = parent["assignee"]["botId"].as_str().unwrap_or("");
        let opened = &task["openedBy"];
        if opened["kind"] != "work" || opened["botId"] != opener || task["closedBy"].is_object() {
            return;
        }
        let at = crate::workspace::now_ms().unwrap_or(0);
        let name = bot_of(reads, opener).map_or_else(
            || opened["name"].as_str().unwrap_or("").to_owned(),
            |opener| name_of(&opener).to_owned(),
        );
        let mut fields = serde_json::Map::new();
        fields.insert(
            "closedBy".into(),
            json!({"botId": opener, "name": name, "at": at}),
        );
        let may_archive = task["archivedAt"].is_null()
            && opened["roomLane"] != true
            && task["pinned"] != true
            && task["projectId"].is_null();
        if may_archive && task["unread"] != true && task["activity"] != "waiting-on-you" {
            fields.insert("archivedAt".into(), json!(at));
        } else if may_archive && task["activity"] != "waiting-on-you" {
            let mut due = opened.clone();
            due["closesAt"] = json!(at);
            fields.insert("openedBy".into(), due);
        }
        self.change_task(reads, turns, lease, (bot, thread), fields, true);
    }
}

/// The title of a thread opened with `thread: "new"`: the one given, or the start of the message.
fn opened_title(call: &Call, sender: &str) -> String {
    if let Some(title) = call.title.as_deref().filter(|title| !title.is_empty()) {
        return title.to_owned();
    }
    let folded: Vec<u16> = omb_backend::harness_mcp::folded_title(&call.message)
        .encode_utf16()
        .take(60)
        .collect();
    let start = String::from_utf16_lossy(&folded);
    let start = start.trim_end_matches('\u{fffd}');
    if start.is_empty() {
        format!("From {sender}")
    } else {
        start.to_owned()
    }
}

/// `openedBy` of the thread a hand-off opens: a standing one says `kind`, one of its own may go when its work ends.
fn opened_by(calling: &Calling, sender: &str, call: &Call, now: u64) -> Value {
    let mut opened = json!({
        "botId": calling.bot_id, "name": sender, "threadId": calling.thread_id, "at": now,
    });
    if call.resume && !call.consult {
        opened["forOwner"] = json!(true);
    }
    if call.thread != "new" {
        opened["kind"] = json!("work");
    } else if call.one_shot {
        opened["oneShot"] = json!(true);
    }
    opened
}

/// A thread of the teammate's that `bot` opened there, still open or archived only because its work ended.
fn opened_by_caller(task: &Value, bot: &str) -> bool {
    (!task["archivedAt"].is_number() || archived_on_result(task))
        && task["openedBy"]["botId"] == bot
        && task["openedBy"]["roomLane"].is_null()
}

fn mode_of(call: &Call) -> &'static str {
    if call.consult {
        "consult"
    } else if call.resume {
        "work"
    } else {
        "notify"
    }
}

/// Handed-off work is still live in the conversation (pinned Node `activeDirect`).
pub(super) fn working(runtime: &omb_backend::runtime_record::Runtime, thread: &str) -> bool {
    runtime
        .store()
        .all(&Filter {
            non_terminal: true,
            assignee_thread_id: Some(thread.to_owned()),
            ..Filter::default()
        })
        .is_ok_and(|rows| rows.iter().any(|row| row.get("parentId").is_some()))
}

/// Sets fields of a task in the snapshot (a null removes one) and tells the apps.
fn edit_task(
    workspace: &crate::workspace::Workspace,
    state: &mut crate::workspace::OrderedState,
    (bot, thread): (&str, &str),
    fields: serde_json::Map<String, Value>,
) {
    let Some(task) = state.snapshot["bots"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .find(|one| one["id"] == bot)
        .and_then(|bot| bot["tasks"].as_array_mut())
        .and_then(|tasks| tasks.iter_mut().find(|task| task["threadId"] == thread))
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    for (key, value) in fields {
        if value.is_null() {
            task.shift_remove(&key);
        } else {
            task.insert(key, value);
        }
    }
    let whole = state.snapshot["bots"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|one| one["id"] == bot)
        .map(crate::workspace::writable::settings);
    if let Some(whole) = whole {
        crate::workspace::writable::publish_task_change(workspace, state, &whole, thread);
    }
}

/// The thread went to the archive because its work ended, not because the person archived it (pinned Node `archivedOnResult`).
fn archived_on_result(task: &Value) -> bool {
    let (opened, closed) = (&task["openedBy"], &task["closedBy"]);
    (opened["oneShot"] == true || opened["kind"] == "work")
        && task["archivedAt"].is_number()
        && closed["botId"] == opened["botId"]
        && closed["at"] == task["archivedAt"]
}

/// A person's message into a hand-off thread that went to the archive because its work ended brings it back out and drops
/// that close, so the work it runs shows (pinned Node `reopenHandedThread`). A thread the person archived stays there.
pub(in crate::workspace) fn reopen_handed(
    workspace: &crate::workspace::Workspace,
    state: &mut crate::workspace::OrderedState,
    held: &WorkspaceLease,
    stored: Option<std::sync::MutexGuard<'_, crate::workspace::projection::StoredBots>>,
    (bot, thread): (&str, &str),
) {
    let Some(task) = state.snapshot["bots"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|one| one["id"] == bot)
        .and_then(|bot| bot["tasks"].as_array())
        .and_then(|tasks| tasks.iter().find(|task| task["threadId"] == thread))
    else {
        return;
    };
    let mut fields = serde_json::Map::new();
    if task["openedBy"]["closesAt"].is_number() {
        let mut kept = task["openedBy"].clone();
        kept.as_object_mut().expect("opened by").remove("closesAt");
        fields.insert("openedBy".into(), kept);
    }
    if archived_on_result(task) {
        fields.insert("archivedAt".into(), Value::Null);
        fields.insert("closedBy".into(), Value::Null);
    }
    if fields.is_empty() {
        return;
    }
    if let Err(cause) = omb_backend::registry::patch_bot_thread(held, bot, thread, &fields) {
        eprintln!("coordinator: a task was not saved: {cause}");
        return;
    }
    if let Some(mut stored) = stored {
        stored.set_task_fields(bot, thread, &fields);
    }
    edit_task(workspace, state, (bot, thread), fields);
}

fn bot_of_thread(reads: &Reads, thread: &str) -> Option<String> {
    let state = reads.app.workspace.state.lock().expect("workspace lock");
    state.snapshot["bots"].as_array()?.iter().find_map(|bot| {
        bot["tasks"]
            .as_array()?
            .iter()
            .any(|task| task["threadId"] == thread)
            .then(|| bot["id"].as_str().map(str::to_owned))
            .flatten()
    })
}

/// `turnsRunInOwnFolder` of pinned Node: whether a conversation's turns run in its own folder, `task-workspaces/<bot>/<thread>`.
pub(super) fn works_in_own_folder(reads: &Reads, bot_id: &str, thread: &str) -> bool {
    let state = reads.app.workspace.state.lock().expect("workspace lock");
    let bot = state.snapshot["bots"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|bot| bot["id"] == bot_id);
    let task = bot
        .and_then(|bot| bot["tasks"].as_array())
        .and_then(|tasks| tasks.iter().find(|task| task["threadId"] == thread));
    match task.and_then(|task| task.get("cwd")) {
        None => bot.is_none_or(|bot| bot["cwd"].as_str().is_none_or(str::is_empty)),
        Some(pinned) => {
            let parts: Vec<&str> = pinned
                .as_str()
                .unwrap_or("")
                .split(['/', '\\'])
                .filter(|part| !part.is_empty())
                .collect();
            parts.len() >= 3
                && parts[parts.len() - 3] == "task-workspaces"
                && parts[parts.len() - 2] == bot_id
                && parts[parts.len() - 1] == thread
        }
    }
}
