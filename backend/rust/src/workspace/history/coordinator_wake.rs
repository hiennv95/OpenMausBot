//! A bot whose teammates all answered is woken: its turn starts in its own conversation with what came back, and ends
//! the record of it (pinned Node server/index.ts, the coordinator host's `run` for a resumed node).
use super::Reads;
mod closing;
mod evidence;
mod files;
mod handoff;
pub(in crate::workspace) use handoff::reopen_handed;
mod queued;
mod returned;
mod rooms;
mod status;
mod threads;
use super::bot_link_dial::Asker;
use super::records::Records;
use crate::workspace::claude_dispatch::{Dispatch, Ended, SendOrigin, publish_row};
use crate::workspace::turn_target::{TurnTarget, hold_message};
use crate::workspace::turn_text::TurnText;
use crate::workspace::writable::ConversationWrites;
use axum::http::StatusCode;
use omb_backend::runtime_record::envelope::{compose_report, compose_resume, withheld_as};
use omb_backend::runtime_record::{Filter, Rec, Runtime, Turn, TurnEnd};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::desktop::FixturePeer;
use crate::workspace::bot_files::ledger::{Node, Place};

const UNREADABLE: &str = "This bot's pause state could not be read, so its turn was not started.";
const NOT_RUN: &str = "This bot could not take its turn now, so it was not started.";
const RESTARTED: &str =
    "OpenMausBot closed before this work finished, and it does not pick it up again.";
const STOPPED: &str = "Coordinated work was stopped";

struct Turns {
    writes: ConversationWrites,
    dispatch: Dispatch,
}

#[derive(Default)]
pub(in crate::workspace) struct Coordinator {
    reads: Mutex<Option<Asker>>,
    turns: Mutex<Option<Arc<Turns>>>,
    /// The conversations a woken turn runs in now, with the row each ends.
    running: Mutex<HashMap<String, String>>,
    /// The turns that run here and the record row each hangs its hand-offs from.
    roots: Mutex<HashMap<String, handoff::Root>>,
    /// Hand-offs recorded here and waiting for their turn.
    children: Mutex<HashSet<String>>,
    /// Hand-offs whose state is shown on the asker's row and the teammate's thread until they end.
    lines: Mutex<HashMap<String, handoff::Tracked>>,
    recovered: AtomicBool,
    /// Hand-offs whose wait is being timed for the line saying what holds them.
    watched: Mutex<HashSet<String>>,
    /// What each running hand-off's turn was told of files, until it ends.
    told: Mutex<HashMap<String, crate::workspace::bot_files::ledger::Told>>,
    /// What bots posted into rooms lately, the room posted into last at the end.
    room_posts: Mutex<Vec<(String, omb_backend::harness_mcp::RoomPostBudget)>>,
    /// What travelled with hand-offs (`handoff-files.json`).
    files: crate::workspace::bot_files::ledger::Ledger,
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn text<'a>(row: &'a Rec, key: &str) -> &'a str {
    row.get(key).and_then(Value::as_str).unwrap_or("")
}

fn ended(row: &Rec) -> bool {
    matches!(text(row, "status"), "completed" | "failed" | "cancelled")
}

fn thread_of(row: &Rec) -> &str {
    row["assignee"]["destination"]["threadId"]
        .as_str()
        .unwrap_or("")
}

impl Coordinator {
    pub(super) fn bind_reads(self: &Arc<Self>, reads: &Reads) {
        let mut stopping = reads.app.stopping.clone();
        *held(&self.reads) = Some(Asker::new(reads));
        let this = Arc::downgrade(self);
        tokio::spawn(async move {
            let _ = stopping.changed().await;
            if let Some(this) = this.upgrade() {
                held(&this.reads).take();
                held(&this.turns).take();
            }
        });
        self.kick();
    }

    pub(in crate::workspace) fn bind_turns(
        self: &Arc<Self>,
        writes: ConversationWrites,
        dispatch: Dispatch,
    ) {
        let turns = Turns {
            writes,
            dispatch: dispatch.clone(),
        };
        if held(&self.turns).replace(Arc::new(turns)).is_none() {
            let this = self.clone();
            let on_ended = this.clone();
            dispatch.on_ended(Arc::new(move |ended| {
                let this = on_ended.clone();
                tokio::spawn(async move { this.ended(ended).await });
            }));
            let stopped = this.clone();
            dispatch.on_stopping(Arc::new(move |lease, thread, reason| {
                stopped.stopping(lease, thread, reason)
            }));
            let began = this.clone();
            dispatch.on_began(Arc::new(move |turn| {
                let this = began.clone();
                Box::pin(async move { this.began(turn).await })
            }));
            this.watch_due();
        }
        self.kick();
    }

    fn kick(self: &Arc<Self>) {
        if held(&self.reads).is_some() && held(&self.turns).is_some() {
            let this = self.clone();
            tokio::spawn(async move { this.wake().await });
        }
    }

    fn reads(&self) -> Option<Reads> {
        held(&self.reads).as_ref().and_then(Asker::reads)
    }

    /// Work this process did not start does not run again: every live row that is not waiting to be woken ends with a
    /// reason, deepest first, and the conversation of each says so, but for a person's own turn that was cut with
    /// nothing handed out, which already ends with its own notice. Work handed in from another place ends on its own.
    fn recover(
        &self,
        runtime: &Runtime,
        (reads, turns, lease): (&Reads, &Turns, &WorkspaceLease),
        woken: &[Turn],
    ) -> io::Result<()> {
        self.load_lines(lease);
        let mut live = runtime.store().all(&Filter {
            non_terminal: true,
            ..Filter::default()
        })?;
        live.retain(|row| {
            text(row, "status") != "resume" && !woken.iter().any(|turn| turn.id == text(row, "id"))
        });
        live.retain(|row| {
            let root = runtime.store().get(text(row, "rootId")).ok().flatten();
            !root.is_some_and(|root| root["requester"]["kind"] == "external_runtime")
        });
        live.sort_by_key(|row| std::cmp::Reverse(row["depth"].as_u64().unwrap_or(0)));
        for row in &live {
            runtime.interrupted(text(row, "id"), RESTARTED)?;
        }
        for row in &live {
            let own_turn =
                text(row, "rootId") == text(row, "id") && text(row, "status") == "running";
            let handed = live
                .iter()
                .any(|child| child.get("parentId") == row.get("id"));
            let thread = thread_of(row);
            let told = (own_turn && !handed)
                || (text(row, "status") == "running" && Self::interrupted_notice(lease, thread));
            let ended = runtime.store().get(text(row, "id"))?;
            if !told && ended.is_some_and(|row| text(&row, "status") == "failed") {
                let bot = row["assignee"]["botId"].as_str().unwrap_or("");
                self.say(reads, turns, lease, bot, thread_of(row), RESTARTED);
            }
        }
        Ok(())
    }

    /// A clean shutdown already wrote "turn interrupted" under the last request of this conversation.
    fn interrupted_notice(lease: &WorkspaceLease, thread: &str) -> bool {
        let Ok(Some(db)) = crate::workspace::history::open_reader(lease.directory()) else {
            return false;
        };
        db.query_row(
            "SELECT 1 FROM messages WHERE thread_id = ?1
               AND json_extract(json, '$.tool.name') = ?2
               AND at >= COALESCE((SELECT MAX(at) FROM messages WHERE thread_id = ?1 AND json_extract(json, '$.role') = 'user'), 0)",
            (thread, format!("error: {}", crate::workspace::history::RESTART_INTERRUPTED)),
            |_| Ok(()),
        )
        .is_ok()
    }

    /// A line in the conversation the person reads, saying why a turn did not run.
    fn say(
        &self,
        reads: &Reads,
        turns: &Turns,
        lease: &WorkspaceLease,
        bot: &str,
        thread: &str,
        words: &str,
    ) {
        let target = TurnTarget {
            bot_id: bot.to_owned(),
            thread: thread.to_owned(),
        };
        let body =
            json!({"kind": "activity", "tool": {"name": format!("error: {words}"), "ok": false}});
        match turns
            .writes
            .writable
            .messages
            .append_activity(lease, thread, body)
        {
            Ok(stored) => publish_row(
                &turns.writes,
                &target,
                &mut reads.app.workspace.state.lock().expect("workspace lock"),
                "message",
                &stored,
                &stored,
            ),
            Err(cause) => {
                eprintln!("coordinator: the reason for {thread} was not written: {cause}")
            }
        }
    }

    fn with_runtime<T>(
        &self,
        reads: &Reads,
        lease: &WorkspaceLease,
        dispatch: &Dispatch,
        act: impl FnOnce(&Runtime) -> io::Result<T>,
    ) -> io::Result<T> {
        reads
            .app
            .workspace
            .records
            .with(reads, lease, dispatch, act)
    }

    fn refusal(reads: &Reads, lease: &WorkspaceLease, bot: &str) -> Option<String> {
        match super::bot_turn_refusal(lease, bot) {
            Ok(Some(words)) => return Some(words),
            Ok(None) => {}
            Err(_) => return Some(UNREADABLE.to_owned()),
        }
        hold_message(&reads.app.workspace, lease, bot)
            .unwrap_or_else(|_| Some(UNREADABLE.to_owned()))
    }

    /// The person stopped this conversation (`stopAwaitingDirect`): what it asked of teammates ends with it, a teammate
    /// whose turn was cut is answered here, and its turn is the one to stop.
    fn stopping(
        self: &Arc<Self>,
        lease: &WorkspaceLease,
        thread: &str,
        reason: Option<&str>,
    ) -> Vec<TurnTarget> {
        let (Some(reads), Some(turns)) = (self.reads(), held(&self.turns).clone()) else {
            return Vec::new();
        };
        let cut = self.with_runtime(&reads, lease, &turns.dispatch, |runtime| {
            let live = runtime.store().all(&Filter {
                non_terminal: true,
                ..Filter::default()
            })?;
            runtime.stop_requester(thread, reason)?;
            let mut running = Vec::new();
            for before in &live {
                let Some(now) = runtime.store().get(text(before, "id"))? else {
                    continue;
                };
                if !ended(&now) {
                    continue;
                }
                if text(before, "status") == "running" && thread_of(before) != thread {
                    running.push(TurnTarget {
                        bot_id: before["assignee"]["botId"]
                            .as_str()
                            .unwrap_or("")
                            .to_owned(),
                        thread: thread_of(before).to_owned(),
                    });
                }
                if let Some(parent) = now
                    .get("parentId")
                    .and_then(Value::as_str)
                    .map(|id| runtime.store().get(id))
                    .transpose()?
                    .flatten()
                {
                    self.report(&reads, &turns, lease, &now, &parent);
                }
            }
            self.refresh_lines(&reads, &turns, lease, runtime);
            Ok(running)
        });
        let this = self.clone();
        tokio::spawn(async move { this.wake().await });
        cut.unwrap_or_default()
    }

    /// Askers whose teammates all answered are woken, each once.
    async fn wake(self: &Arc<Self>) {
        let (Some(reads), Some(turns)) = (self.reads(), held(&self.turns).clone()) else {
            return;
        };
        let lease = reads.lease.clone().lock_owned().await;
        let (this, asked, via) = (self.clone(), reads.clone(), turns.clone());
        let Ok((lease, due)) = tokio::task::spawn_blocking(move || {
            let due = this.with_runtime(&asked, &lease, &via.dispatch, |runtime| {
                let due = runtime.tick_for(&|id| {
                    held(&this.children).contains(id)
                        || runtime
                            .store()
                            .get(id)
                            .ok()
                            .flatten()
                            .is_some_and(|row| text(&row, "status") == "resume")
                })?;
                if !this.recovered.swap(true, Ordering::Relaxed) {
                    this.recover(runtime, (&asked, &via, &lease), &due)?;
                }
                this.refresh_lines(&asked, &via, &lease, runtime);
                for row in runtime.store().all(&Filter {
                    non_terminal: true,
                    ..Filter::default()
                })? {
                    if matches!(text(&row, "status"), "queued" | "resume")
                        && row.get("parentId").is_some()
                    {
                        this.watch_queued(text(&row, "id").to_owned());
                    }
                }
                Ok(due)
            });
            (lease, due)
        })
        .await
        else {
            return;
        };
        let Ok(due) = due else { return };
        let mut spare = Some(lease);
        let mut failed = false;
        for turn in due {
            let lease = match spare.take() {
                Some(lease) => lease,
                None => reads.lease.clone().lock_owned().await,
            };
            failed |= !if turn.resumed {
                self.start(&reads, &turns, lease, turn).await
            } else {
                self.start_child(&reads, &turns, lease, turn).await
            };
        }
        if failed {
            Box::pin(self.wake()).await;
        }
    }

    /// Whether the turn began; when it did not, the record already says why.
    async fn start(
        self: &Arc<Self>,
        reads: &Reads,
        turns: &Arc<Turns>,
        lease: tokio::sync::OwnedMutexGuard<WorkspaceLease>,
        turn: Turn,
    ) -> bool {
        let Ok(Some(row)) = self.with_runtime(reads, &lease, &turns.dispatch, |runtime| {
            runtime.store().get(&turn.id)
        }) else {
            drop(lease);
            self.settle(&turn.id, false, UNREADABLE, None).await;
            return false;
        };
        let (bot, thread) = (
            text(&row, "assignee").to_owned(),
            thread_of(&row).to_owned(),
        );
        let bot = row["assignee"]["botId"].as_str().unwrap_or(&bot).to_owned();
        let target = TurnTarget {
            bot_id: bot.clone(),
            thread: thread.clone(),
        };
        let named = |child: &Rec| {
            Records::name(reads, child["assignee"]["botId"].as_str().unwrap_or(""))
                .unwrap_or_else(|| "Teammate".to_owned())
        };
        let reports: Vec<String> = turn
            .settled
            .iter()
            .map(|child| {
                let readable = match child["delivered"]["withheld"].as_str() {
                    Some(problem) => withheld_as(child, problem),
                    None => child.clone(),
                };
                compose_report(&readable, &named(child))
            })
            .collect();
        let words = compose_resume(&row, None, &reports);
        let children = self
            .with_runtime(reads, &lease, &turns.dispatch, |runtime| {
                runtime.store().children(&turn.id)
            })
            .unwrap_or_default();
        let node = Node::of(&row);
        let kids: Vec<(Node, bool)> = children
            .iter()
            .map(|child| {
                (
                    Node::of(child),
                    reads.app.workspace.records.withheld(child, &row).is_some(),
                )
            })
            .collect();
        let place = Place {
            dir: lease.directory(),
            now: crate::workspace::now_ms().unwrap_or(0),
        };
        let told = self
            .files
            .awaits(lease.directory(), &node, true, false, &kids)
            .then(|| {
                self.files.for_turn(
                    &place,
                    &node,
                    true,
                    false,
                    &kids,
                    handoff::works_in_own_folder(reads, &bot, &thread),
                )
            });
        let words = match told
            .as_ref()
            .map(|told| told.text.as_str())
            .filter(|text| !text.is_empty())
        {
            Some(files) => format!("{words}\n\n{files}"),
            None => words,
        };
        if let Some(told) = told {
            held(&self.told).insert(turn.id.clone(), told);
        }
        let who: Vec<String> = {
            let mut seen = Vec::new();
            for child in &children {
                let name = named(child);
                if !seen.contains(&name) {
                    seen.push(name);
                }
            }
            seen
        };
        let line = if who.is_empty() {
            "Back with the work it handed on, reviewing".to_owned()
        } else {
            format!("Resumed with {} results, reviewing", who.join(", "))
        };
        let why = Self::refusal(reads, &lease, &bot);
        let failure = match why {
            Some(words) => {
                drop(lease);
                Some(words)
            }
            None => {
                held(&self.running).insert(thread.clone(), turn.id.clone());
                let response = turns.dispatch.clone().start(
                    turns.writes.clone(),
                    lease,
                    target,
                    TurnText {
                        text: words,
                        context: None,
                        reply: None,
                        line: Some(Box::new(
                            json!({"kind": "activity", "tool": {"name": line, "ok": true}}),
                        )),
                    },
                    SendOrigin {
                        send_id: None,
                        follow_up: None,
                        peer: FixturePeer::Local,
                    },
                );
                (!response.status().is_success() && response.status() != StatusCode::ACCEPTED)
                    .then(|| NOT_RUN.to_owned())
            }
        };
        let Some(failure) = failure else {
            return true;
        };
        held(&self.running).remove(&thread);
        self.settle(&turn.id, false, &failure, Some((&bot, &thread)))
            .await;
        false
    }

    /// Ends the row; a failure is also said in the conversation of the bot it ran in.
    async fn settle(self: &Arc<Self>, id: &str, ok: bool, words: &str, said: Option<(&str, &str)>) {
        self.settle_as(id, ok, words, said, false).await;
    }

    /// `bare`: the turn never ran, so it has no evidence to leave.
    async fn settle_as(
        self: &Arc<Self>,
        id: &str,
        ok: bool,
        words: &str,
        said: Option<(&str, &str)>,
        bare: bool,
    ) {
        let (Some(reads), Some(turns)) = (self.reads(), held(&self.turns).clone()) else {
            return;
        };
        let lease = reads.lease.clone().lock_owned().await;
        let (this, id, words) = (self.clone(), id.to_owned(), words.to_owned());
        let said = said.map(|(bot, thread)| (bot.to_owned(), thread.to_owned()));
        let told = held(&self.told).remove(&id);
        let _ = tokio::task::spawn_blocking(move || {
            if let Some(told) = told.filter(|_| !ok) {
                let place = Place {
                    dir: lease.directory(),
                    now: crate::workspace::now_ms().unwrap_or(0),
                };
                this.files.undo(&place, &told);
            }
            if let Some((bot, thread)) = said.clone().filter(|_| !ok) {
                this.say(&reads, &turns, &lease, &bot, &thread, &words);
            }
            let ended = this.with_runtime(&reads, &lease, &turns.dispatch, |runtime| {
                let already = runtime.store().get(&id)?.is_some_and(|row| ended(&row));
                let evidence = if bare {
                    None
                } else if said.is_some() {
                    Some(json!({
                        "toolCalls": 0, "okToolCalls": 0,
                        "errors": [format!("error: {words}")],
                    }))
                } else {
                    Some(this.left(&reads, runtime, &id))
                };
                runtime.turn_ended(
                    &id,
                    &TurnEnd {
                        ok,
                        text: words.clone(),
                        stalled: false,
                        evidence,
                    },
                )?;
                let child = runtime.store().get(&id)?;
                let parent = match child
                    .as_ref()
                    .and_then(|row| row.get("parentId"))
                    .and_then(Value::as_str)
                {
                    Some(parent) => runtime.store().get(parent)?,
                    None => None,
                };
                if let (Some(child), Some(parent), false) = (child, parent, already) {
                    this.report(&reads, &turns, &lease, &child, &parent);
                    this.finish_work(&reads, &turns, &lease, &child, &parent, runtime);
                }
                this.refresh_lines(&reads, &turns, &lease, runtime);
                Ok(())
            });
            if let Err(cause) = ended {
                eprintln!("coordinator: {id} could not be ended: {cause}");
            }
        })
        .await;
    }

    async fn ended(self: Arc<Self>, ended: Ended) {
        let Some(id) = held(&self.running).remove(&ended.thread) else {
            let root = held(&self.roots).remove(&ended.thread);
            if let Some(root) = root {
                self.end_root(root, ended).await;
                self.wake().await;
            }
            return;
        };
        held(&self.roots).remove(&ended.thread);
        let (ok, words) = if ended.stopped {
            (false, STOPPED.to_owned())
        } else {
            (ended.ok, ended.text)
        };
        self.settle(&id, ok, &words, None).await;
        self.wake().await;
    }
}
