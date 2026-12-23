//! A bot whose teammates all answered is woken: its turn starts in its own conversation with what came back, and ends
//! the record of it (pinned Node server/index.ts, the coordinator host's `run` for a resumed node).
use super::Reads;
use super::bot_link_dial::Asker;
use crate::workspace::claude_dispatch::{Dispatch, Ended, SendOrigin, publish_row};
use crate::workspace::turn_target::{TurnTarget, hold_message};
use crate::workspace::turn_text::TurnText;
use crate::workspace::writable::ConversationWrites;
use axum::http::StatusCode;
use omb_backend::runtime_record::envelope::{compose_report, compose_resume, withheld_as};
use omb_backend::runtime_record::{Limits, Rec, Runtime, Store, Turn, TurnEnd};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::desktop::FixturePeer;

const UNREADABLE: &str = "This bot's pause state could not be read, so its turn was not started.";
const NOT_RUN: &str = "This bot could not take its turn now, so it was not started.";
const STOPPED: &str = "Coordinated work was stopped";

/// What a bot is, as the record's checks and words need it.
struct Facts {
    name: String,
    hidden: bool,
    threads: HashSet<String>,
}

type Roster = Arc<Mutex<HashMap<String, Facts>>>;

struct Turns {
    writes: ConversationWrites,
    dispatch: Dispatch,
}

#[derive(Default)]
pub(in crate::workspace) struct Coordinator {
    reads: Mutex<Option<Asker>>,
    turns: Mutex<Option<Arc<Turns>>>,
    runtime: Mutex<Option<Runtime>>,
    roster: Roster,
    /// The conversations a woken turn runs in now, with the row each ends.
    running: Mutex<HashMap<String, String>>,
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn text<'a>(row: &'a Rec, key: &str) -> &'a str {
    row.get(key).and_then(Value::as_str).unwrap_or("")
}

fn thread_of(row: &Rec) -> &str {
    row["assignee"]["destination"]["threadId"]
        .as_str()
        .unwrap_or("")
}

fn now() -> u64 {
    crate::workspace::now_ms().unwrap_or(0)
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
            dispatch.on_ended(Arc::new(move |ended| {
                let this = this.clone();
                tokio::spawn(async move { this.ended(ended).await });
            }));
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

    fn with_runtime<T>(
        &self,
        lease: &WorkspaceLease,
        dispatch: &Dispatch,
        act: impl FnOnce(&Runtime) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut slot = held(&self.runtime);
        if slot.is_none() {
            let store = Store::open(&lease.directory().join("runtime.db"))?;
            let (dispatch, roster) = (dispatch.clone(), self.roster.clone());
            *slot = Some(
                Runtime::new(store, Limits::default(), now)
                    .engaging(move |thread| dispatch.engaged(thread))
                    .validating(move |node, parent| problem(&held(&roster), node, parent)),
            );
        }
        act(slot.as_ref().expect("runtime opened"))
    }

    fn refresh(&self, reads: &Reads) {
        let state = reads.app.workspace.state.lock().expect("workspace lock");
        let bots = state.snapshot["bots"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        *held(&self.roster) = bots
            .iter()
            .filter_map(|bot| {
                let tasks = bot["tasks"].as_array()?;
                Some((
                    bot["id"].as_str()?.to_owned(),
                    Facts {
                        name: bot["name"].as_str().unwrap_or("").to_owned(),
                        hidden: bot["hidden"] == true,
                        threads: tasks
                            .iter()
                            .filter_map(|task| task["threadId"].as_str().map(str::to_owned))
                            .collect(),
                    },
                ))
            })
            .collect();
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

    /// Askers whose teammates all answered are woken, each once.
    async fn wake(self: &Arc<Self>) {
        let (Some(reads), Some(turns)) = (self.reads(), held(&self.turns).clone()) else {
            return;
        };
        let lease = reads.lease.clone().lock_owned().await;
        self.refresh(&reads);
        let this = self.clone();
        let dispatch = turns.dispatch.clone();
        let Ok((lease, due)) = tokio::task::spawn_blocking(move || {
            let due = this.with_runtime(&lease, &dispatch, |runtime| {
                runtime.tick_for(&|id| {
                    runtime
                        .store()
                        .get(id)
                        .ok()
                        .flatten()
                        .is_some_and(|row| text(&row, "status") == "resume")
                })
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
        for turn in due.into_iter().filter(|turn| turn.resumed) {
            let lease = match spare.take() {
                Some(lease) => lease,
                None => reads.lease.clone().lock_owned().await,
            };
            failed |= !self.start(&reads, &turns, lease, turn).await;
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
        let Some(Some(row)) = self
            .with_runtime(&lease, &turns.dispatch, |runtime| {
                runtime.store().get(&turn.id)
            })
            .ok()
        else {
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
            held(&self.roster)
                .get(child["assignee"]["botId"].as_str().unwrap_or(""))
                .map_or_else(|| "Teammate".to_owned(), |facts| facts.name.clone())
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
        let who: Vec<String> = {
            let children = self
                .with_runtime(&lease, &turns.dispatch, |runtime| {
                    runtime.store().children(&turn.id)
                })
                .unwrap_or_default();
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
        if why.is_none() {
            match turns.writes.writable.messages.append_activity(
                &lease,
                &thread,
                json!({"kind": "activity", "tool": {"name": line, "ok": true}}),
            ) {
                Ok(stored) => publish_row(
                    &turns.writes,
                    &target,
                    &mut turns
                        .writes
                        .app
                        .workspace
                        .state
                        .lock()
                        .expect("workspace lock"),
                    "message",
                    &stored,
                    &stored,
                ),
                Err(cause) => eprintln!(
                    "coordinator: the line for {} was not written: {cause}",
                    turn.id
                ),
            }
        }
        let failure = match why {
            Some(words) => Some(words),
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
        self.settle(&turn.id, false, &failure).await;
        false
    }

    async fn settle(self: &Arc<Self>, id: &str, ok: bool, words: &str) {
        let (Some(reads), Some(turns)) = (self.reads(), held(&self.turns).clone()) else {
            return;
        };
        let lease = reads.lease.clone().lock_owned().await;
        let (this, id, words) = (self.clone(), id.to_owned(), words.to_owned());
        let _ = tokio::task::spawn_blocking(move || {
            let ended = this.with_runtime(&lease, &turns.dispatch, |runtime| {
                runtime.turn_ended(
                    &id,
                    &TurnEnd {
                        ok,
                        text: words.clone(),
                        stalled: false,
                        evidence: Some(json!({
                            "toolCalls": 0, "okToolCalls": 0,
                            "errors": if ok { json!([]) } else { json!([format!("error: {words}")]) },
                        })),
                    },
                )
            });
            if let Err(cause) = ended {
                eprintln!("coordinator: {id} could not be ended: {cause}");
            }
        })
        .await;
    }

    async fn ended(self: Arc<Self>, ended: Ended) {
        let Some(id) = held(&self.running).remove(&ended.thread) else {
            return;
        };
        let (ok, words) = if ended.stopped {
            (false, STOPPED.to_owned())
        } else {
            (ended.ok, ended.text)
        };
        self.settle(&id, ok, &words).await;
        self.wake().await;
    }
}

/// What the host refuses to let a node run: the bot, or the conversation it runs in, is gone.
fn problem(roster: &HashMap<String, Facts>, node: &Rec, parent: Option<&Rec>) -> Option<String> {
    let bot = node["assignee"]["botId"].as_str().unwrap_or("");
    if bot.starts_with("link-") || node["assignee"]["destination"]["groupId"].is_string() {
        return None;
    }
    let Some(facts) = roster.get(bot).filter(|facts| !facts.hidden) else {
        return Some("The addressed agent no longer exists".to_owned());
    };
    if !facts.threads.contains(thread_of(node)) {
        return Some("Destination bot task no longer exists".to_owned());
    }
    let from = parent?;
    let source = from["assignee"]["botId"].as_str().unwrap_or("");
    if source.starts_with("link-") {
        return None;
    }
    let gone = roster
        .get(source)
        .is_none_or(|facts| facts.hidden || !facts.threads.contains(thread_of(from)));
    gone.then(|| "Source membership or task was removed".to_owned())
}
