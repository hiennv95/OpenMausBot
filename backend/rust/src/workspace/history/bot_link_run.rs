//! Work another of the person's places hands to a bot here: it is recorded, run as a turn in a thread of its own, and
//! its result goes back (pinned Node server/bot-link/link.ts `start`, `recordResult`, `cancelDirect`).
use super::Reads;
use super::bot_link_dial::Asker;
use super::bot_link_local::{facts, store};
use super::bot_link_sync::Live;
use crate::desktop::FixturePeer;
use crate::workspace::claude_dispatch::{Dispatch, Ended, SendOrigin, publish_row};
use crate::workspace::turn_target::{TurnTarget, hold_message};
use crate::workspace::turn_text::TurnText;
use crate::workspace::writable::{ConversationWrites, task_create};
use axum::http::StatusCode;
use omb_backend::bot_link::run::{self, directory};
use omb_backend::bot_link::{Read, dial, frames, spool};
use omb_backend::runtime_record::{Address, BeginTurn, Enqueue, Opener, Runtime, TurnEnd};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

const UNREADABLE: &str = "This bot's pause state could not be read, so the work was not started.";
const NOT_RUN: &str = "This bot could not take the work now, so it was not started.";
const CUT: &str = "OpenMausBot closed before this work finished, and it does not pick it up again.";
const FILES: &str = "The files sent with this are not all here, so the work was not started.";
const NOT_ASK: &str = "This server runs work for another place only for a bot at the Ask level for now, so it was not started.";
const UNGRANTED_LEVEL: &str =
    "This bot's level is not one this place runs for another place, so the work was not started.";
const NOT_NOTIFIED: &str =
    "This server does not run work that wants no answer yet, so it was not started.";

struct Turns {
    writes: ConversationWrites,
    dispatch: Dispatch,
}

/// A hand-off recorded and waiting for its turn.
struct Job {
    handoff: String,
    from: String,
    place: String,
    peer: String,
    cloud: bool,
    bot: String,
    thread: String,
    text: String,
}

/// A hand-off whose turn runs now.
struct Running {
    job: Job,
    child: String,
}

#[derive(Default)]
pub(in crate::workspace) struct Runs {
    reads: Mutex<Option<Asker>>,
    turns: Mutex<Option<Arc<Turns>>>,
    accepting: Mutex<HashSet<String>>,
    jobs: Mutex<HashMap<String, Job>>,
    running: Mutex<HashMap<String, Running>>,
    /// The first place to be spoken to since this process began has had the runtime looked over.
    looked: std::sync::atomic::AtomicBool,
    /// Results whose files are being put at the place that asked.
    pub(super) pushing: Mutex<HashSet<String>>,
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn text_of<'a>(row: &'a Map<String, Value>, key: &str) -> &'a str {
    row.get(key).and_then(Value::as_str).unwrap_or("")
}

fn now() -> u64 {
    crate::workspace::now_ms().unwrap_or(0)
}

impl Runs {
    pub(super) fn bind_reads(self: &Arc<Self>, reads: Reads) {
        reads.link.bind(self.clone());
        let mut stopping = reads.app.stopping.clone();
        *held(&self.reads) = Some(Asker::new(&reads));
        let runs = Arc::downgrade(self);
        tokio::spawn(async move {
            let _ = stopping.changed().await;
            if let Some(runs) = runs.upgrade() {
                runs.unbind();
            }
        });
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
        let first = held(&self.turns).replace(Arc::new(turns)).is_none();
        if first {
            let runs = self.clone();
            dispatch.on_ended(Arc::new(move |ended| {
                let runs = runs.clone();
                tokio::spawn(async move { runs.ended(ended).await });
            }));
        }
    }

    pub(super) fn reads(&self) -> Option<Reads> {
        held(&self.reads).as_ref().and_then(Asker::reads)
    }

    fn turns(&self) -> Option<Arc<Turns>> {
        held(&self.turns).clone()
    }

    /// The server is stopping: what this holds of the workspace is let go, so the workspace can be released.
    fn unbind(&self) {
        held(&self.reads).take();
        held(&self.turns).take();
    }

    pub(super) fn enabled(&self) -> bool {
        held(&self.turns).is_some()
    }

    pub(super) fn with_runtime<T>(
        &self,
        lease: &WorkspaceLease,
        act: impl FnOnce(&Runtime) -> io::Result<T>,
    ) -> io::Result<T> {
        let turns = self
            .turns()
            .ok_or_else(|| io::Error::other("work for another place is off"))?;
        let reads = self
            .reads()
            .ok_or_else(|| io::Error::other("work for another place is off"))?;
        reads
            .app
            .workspace
            .records
            .with(&reads, lease, &turns.dispatch, act)
    }

    /// The words a hand-off's child assignment ended with.
    pub(super) fn child_result(&self, lease: &WorkspaceLease, child: &str) -> Option<String> {
        self.with_runtime(lease, |runtime| runtime.store().get(child))
            .ok()
            .flatten()
            .map(|row| text_of(&row, "result").to_owned())
    }

    fn refusal(&self, lease: &WorkspaceLease, bot: &str) -> Option<String> {
        let reads = self.reads()?;
        match super::bot_turn_refusal(lease, bot) {
            Ok(Some(words)) => return Some(words),
            Ok(None) => {}
            Err(_) => return Some(UNREADABLE.to_owned()),
        }
        match hold_message(&reads.app.workspace, lease, bot) {
            Ok(words) => words,
            Err(_) => Some(UNREADABLE.to_owned()),
        }
    }

    /// The bots this place tells the others of, now.
    pub(super) fn offer(&self, lease: &WorkspaceLease, live: &Live) {
        let Some(reads) = self.reads() else {
            return;
        };
        let bots = reads
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock")
            .snapshot["bots"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        live.offer(directory(&bots, &|id| self.refusal(lease, id).is_some()));
    }

    /// Hand-offs this place has not seen are started, each once.
    pub(super) fn accept(
        self: &Arc<Self>,
        key: &str,
        dialed: bool,
        handoffs: Vec<frames::Handoff>,
    ) {
        for handoff in handoffs {
            if !held(&self.accepting).insert(handoff.id.clone()) {
                continue;
            }
            let (runs, key) = (self.clone(), key.to_owned());
            tokio::spawn(async move {
                let id = handoff.id.clone();
                runs.accepted(&key, dialed, &handoff).await;
                held(&runs.accepting).remove(&id);
                runs.launch().await;
            });
        }
    }

    /// The files a hand-off over a link this place asked names are got from the place that sent it, each only when it is
    /// not already here whole. One that cannot be got leaves the hand-off refused, where Node asks again later. Nothing is
    /// got for a place that may not have work run here. Returns the sign-in of the link it asked over.
    async fn pull_files(reads: &Reads, key: &str, handoff: &frames::Handoff) -> Option<String> {
        let lease = reads.lease.clone().lock_owned().await;
        let (reads, own) = (reads.clone(), key.to_owned());
        let Ok(Some((origin, token, root))) = tokio::task::spawn_blocking(move || {
            let Read::Link(state) = facts(&reads, &lease).ok()?.state else {
                return None;
            };
            let cloud = run::source_kind(&state, &own).as_deref() == Some("cloud");
            if !reads.app.desktop.link_commands().lets(cloud, &own) {
                return None;
            }
            let link = &state["links"][&own];
            Some((
                link["origin"].as_str()?.to_owned(),
                link["token"].as_str()?.to_owned(),
                lease.directory().join(spool::DIRECTORY),
            ))
        })
        .await
        else {
            return None;
        };
        let folder = root.join(spool::folder(key, &handoff.id)).join("sent");
        for (index, file) in handoff.files.iter().enumerate() {
            let path = folder.join(spool::file_name(index as i64, &file.name));
            if file.bytes > spool::FILE_MAX_BYTES
                || std::fs::metadata(&path).is_ok_and(|meta| meta.len() == file.bytes)
            {
                continue;
            }
            let Ok(bytes) = dial::pull(
                &origin,
                &token,
                (&handoff.id, index, &file.name),
                file.bytes as usize,
            )
            .await
            else {
                break;
            };
            let directory = folder.clone();
            let kept = tokio::task::spawn_blocking(move || {
                use std::io::Write;
                use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&directory)?;
                std::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .mode(0o600)
                    .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
                    .open(&path)?
                    .write_all(&bytes)
            })
            .await;
            if !matches!(kept, Ok(Ok(()))) {
                break;
            }
        }
        Some(token)
    }

    async fn accepted(self: &Arc<Self>, key: &str, dialed: bool, handoff: &frames::Handoff) {
        let (Some(reads), Some(turns)) = (self.reads(), self.turns()) else {
            return;
        };
        let asked_over = if dialed && !handoff.files.is_empty() {
            Self::pull_files(&reads, key, handoff).await
        } else {
            None
        };
        let lease = reads.lease.clone().lock_owned().await;
        let (runs, reads, writes) = (self.clone(), reads.clone(), turns.writes.clone());
        let (key, handoff) = (key.to_owned(), handoff.clone());
        let _ = tokio::task::spawn_blocking(move || {
            let mut lease = lease;
            let id = handoff.id.clone();
            let over = asked_over.is_some_and(|token| {
                !facts(&reads, &lease).is_ok_and(|facts| match facts.state {
                    Read::Link(state) => {
                        state["links"][&key]["token"] == token.as_str()
                            && state["work"].get(&id).is_none()
                    }
                    _ => false,
                })
            });
            if over {
                super::bot_link_file::remove_folder(lease.directory(), &key, &id);
                return;
            }
            if let Err(cause) = runs.begin(&reads, &writes, &mut lease, &key, dialed, &handoff) {
                eprintln!("bot link: work {id} could not be recorded: {cause}");
            }
        })
        .await;
    }

    fn begin(
        &self,
        reads: &Reads,
        writes: &ConversationWrites,
        lease: &mut WorkspaceLease,
        key: &str,
        dialed: bool,
        h: &frames::Handoff,
    ) -> io::Result<()> {
        let Read::Link(mut state) = facts(reads, lease)?.state else {
            return Ok(());
        };
        let field = if dialed { "links" } else { "peers" };
        if state[field].get(key).is_none() || state["work"].get(&h.id).is_some() {
            return Ok(());
        }
        let bot = reads
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock")
            .snapshot["bots"]
            .as_array()
            .and_then(|bots| bots.iter().find(|bot| bot["id"] == h.to.as_str()).cloned());
        let place = state[field][key]["place"]["name"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let cloud = run::source_kind(&state, key).as_deref() == Some("cloud");
        let granted = reads.app.desktop.link_commands().lets(cloud, key);
        let refused = |words: &str| -> Option<String> { Some(words.to_owned()) };
        let words = match &bot {
            None => refused(run::NO_BOT),
            Some(bot) if bot["hidden"] == true || bot["movedTo"]["state"] == "moved" => {
                refused(run::NO_BOT)
            }
            Some(_) if h.thread.contains(":room:") || h.thread.contains("room-") => {
                refused(run::ROOM)
            }
            Some(_) if h.mode == "notify" => refused(NOT_NOTIFIED),
            Some(bot) if bot["chiefOfStaff"] == true => refused(run::CHIEF),
            Some(bot) => self
                .refusal(lease, &h.to)
                .or_else(|| (!granted).then(|| run::engine_refusal(cloud, &place)))
                .or_else(|| (bot["approvalMode"] != "ask").then(|| NOT_ASK.to_owned()))
                .or_else(|| {
                    run::level_of(bot)
                        .is_none()
                        .then(|| UNGRANTED_LEVEL.to_owned())
                }),
        };
        let words = words.or_else(|| {
            h.files
                .iter()
                .enumerate()
                .any(|(index, file)| {
                    let path = lease
                        .directory()
                        .join(spool::DIRECTORY)
                        .join(spool::folder(key, &h.id))
                        .join("sent")
                        .join(spool::file_name(index as i64, &file.name));
                    std::fs::metadata(path).map_or(true, |meta| meta.len() != file.bytes)
                })
                .then(|| FILES.to_owned())
        });
        let Some(bot) = bot else {
            return self.refuse(reads, lease, state, key, h, run::NO_BOT);
        };
        if let Some(words) = words {
            return self.refuse(reads, lease, state, key, h, &words);
        }
        let level = run::level_of(&bot).expect("level checked").to_owned();
        let root = run::root(&h.id);
        let address = Address {
            bot_id: run::address(key, &h.from_bot),
            thread_id: root.clone(),
            group_id: None,
        };
        let mut origin = json!({
            "kind": h.origin,
            "source": if h.origin == "routine" { "routine" } else { "peer" },
            "ref": h.from_thread,
        });
        if let Some(quote) = &h.quote {
            origin["quote"] = json!(quote);
        }
        let begun = self.with_runtime(lease, |runtime| {
            runtime.begin_turn(BeginTurn {
                id: root.clone(),
                address: address.clone(),
                brief: h.text.clone(),
                level: level.clone(),
                opener: Opener {
                    origin,
                    requester: json!({
                        "kind": "external_runtime", "runId": root,
                        "botId": address.bot_id, "threadId": address.thread_id,
                    }),
                },
                goal_run_id: None,
            })
        });
        let recorded = begun.and_then(|_| {
            self.record(
                writes,
                lease,
                &mut state,
                (key, h, &bot),
                (&level, &address),
            )
        });
        match recorded {
            Ok(()) => store(lease, Some(&state)),
            Err(cause) => {
                let _ = self.with_runtime(lease, |runtime| {
                    runtime.end_turn(
                        &root,
                        &TurnEnd {
                            ok: false,
                            text: cause.to_string(),
                            stalled: false,
                            evidence: None,
                        },
                    )
                });
                self.refuse(reads, lease, state, key, h, NOT_RUN)
            }
        }
    }

    fn record(
        &self,
        writes: &ConversationWrites,
        lease: &mut WorkspaceLease,
        state: &mut Map<String, Value>,
        (key, h, bot): (&str, &frames::Handoff, &Value),
        (level, address): (&str, &Address),
    ) -> io::Result<()> {
        let now = now();
        let bot_id = h.to.as_str();
        let slot = format!("{key}:{}", h.thread);
        let kept = state["threads"][&slot]["threadId"]
            .as_str()
            .filter(|thread| {
                bot["tasks"]
                    .as_array()
                    .is_some_and(|tasks| tasks.iter().any(|task| task["threadId"] == *thread))
            })
            .map(str::to_owned);
        let thread = match kept {
            Some(thread) => thread,
            None => {
                let response = task_create::persist(
                    writes,
                    lease,
                    bot_id,
                    task_create::NewTask {
                        title: run::thread_title(&h.from_name),
                        select: false,
                        approval: None,
                        send_id: None,
                        cwd: None,
                        project: None,
                        quiet: false,
                        start: None,
                        device: None,
                        opened_by: Some(json!({
                            "botId": address.bot_id, "name": h.from_name,
                            "threadId": address.thread_id, "at": now, "kind": "work",
                        })),
                        thread_id: None,
                    },
                );
                if !response.status().is_success() {
                    return Err(io::Error::other("that bot is no longer here"));
                }
                let body = tokio::runtime::Handle::current()
                    .block_on(axum::body::to_bytes(response.into_body(), 1 << 20))
                    .map_err(io::Error::other)?;
                let made: Value = serde_json::from_slice(&body)?;
                made["task"]["threadId"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("the new thread has no id"))?
                    .to_owned()
            }
        };
        state["threads"][&slot] = json!({"threadId": thread, "at": now});
        let queued = self
            .with_runtime(lease, |runtime| {
                runtime
                    .enqueue(Enqueue {
                        source: address.clone(),
                        generation: address.thread_id.clone(),
                        target: Address {
                            bot_id: bot_id.to_owned(),
                            thread_id: thread.clone(),
                            group_id: None,
                        },
                        text: h.text.clone(),
                        mode: h.mode.clone(),
                        reply: Some("poll".to_owned()),
                        standing: true,
                        done_when: h.done_when.clone(),
                        own_level: level.to_owned(),
                        rework: false,
                        fan_out: None,
                        own_thread: false,
                    })
                    .map_err(|cause| io::Error::other(cause.0))
            })?
            .node;
        let child = text_of(&queued, "id").to_owned();
        let mut work =
            json!({"peer": key, "root": address.thread_id, "from": h.from_name, "at": now});
        if let Some(person) = &h.person {
            work["person"] = json!(person);
        }
        work["child"] = json!(child);
        state["work"][&h.id] = work;
        let files: Vec<String> = h
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| {
                lease
                    .directory()
                    .join(spool::DIRECTORY)
                    .join(spool::folder(key, &h.id))
                    .join("sent")
                    .join(spool::file_name(index as i64, &file.name))
                    .display()
                    .to_string()
            })
            .collect();
        held(&self.jobs).insert(
            child,
            Job {
                handoff: h.id.clone(),
                from: h.from_name.clone(),
                place: state["peers"][key]["place"]["name"]
                    .as_str()
                    .or_else(|| state["links"][key]["place"]["name"].as_str())
                    .unwrap_or("")
                    .to_owned(),
                peer: key.to_owned(),
                cloud: run::source_kind(state, key).as_deref() == Some("cloud"),
                bot: bot_id.to_owned(),
                thread: thread.clone(),
                text: run::turn_text(
                    &h.id,
                    &h.from_name,
                    state["peers"][key]["place"]["name"]
                        .as_str()
                        .or_else(|| state["links"][key]["place"]["name"].as_str())
                        .unwrap_or(""),
                    &h.text,
                    h.done_when.as_deref(),
                    &files,
                ),
            },
        );
        if let Some(main) = bot["mainThreadId"].as_str().filter(|main| *main != thread) {
            let summary = run::summary(&h.text);
            let line = json!({
                "kind": "activity",
                "tool": {
                    "ok": true,
                    "name": format!("{} asked me: {summary}", h.from_name),
                    "nameCode": "chat.notice.askedMe",
                    "nameParams": {"bot": h.from_name, "title": summary},
                },
                "threadRef": {"botId": bot_id, "threadId": thread, "title": run::thread_title(&h.from_name)},
                "askedBy": {"botId": address.bot_id, "name": h.from_name, "threadIds": [thread]},
            });
            match writes.writable.messages.append_activity(lease, main, line) {
                Ok(row) => publish_row(
                    writes,
                    &TurnTarget {
                        bot_id: bot_id.to_owned(),
                        thread: main.to_owned(),
                    },
                    &mut writes.app.workspace.state.lock().expect("workspace lock"),
                    "message",
                    &row,
                    &row,
                ),
                Err(cause) => eprintln!(
                    "bot link: the line for work {} was not written: {cause}",
                    h.id
                ),
            }
        }
        self.with_runtime(lease, |runtime| {
            runtime.end_turn(
                &address.thread_id,
                &TurnEnd {
                    ok: true,
                    text: String::new(),
                    stalled: false,
                    evidence: None,
                },
            )
        })
    }

    fn refuse(
        &self,
        reads: &Reads,
        lease: &WorkspaceLease,
        mut state: Map<String, Value>,
        key: &str,
        h: &frames::Handoff,
        words: &str,
    ) -> io::Result<()> {
        let frame = frames::refuse(
            &mut state,
            key,
            &h.id,
            &h.from_name,
            h.person.clone(),
            now(),
            words,
        );
        store(lease, Some(&state))?;
        super::bot_link_file::remove_folder(lease.directory(), key, &h.id);
        self.say(reads, &state, key, frame);
        Ok(())
    }

    /// A result goes to the place that asked, if it is still linked.
    fn say(&self, reads: &Reads, state: &Map<String, Value>, key: &str, frame: Value) {
        let one = state["peers"].get(key).or_else(|| state["links"].get(key));
        if let Some(one) = one {
            let level = one["level"].as_u64().map_or(1, |level| level.min(3) as u8);
            reads.link.send(key, level, frame);
        }
    }

    /// Turns that are due start, each once.
    async fn launch(self: &Arc<Self>) {
        let (Some(reads), Some(turns)) = (self.reads(), self.turns()) else {
            return;
        };
        let lease = reads.lease.clone().lock_owned().await;
        let runs = self.clone();
        let Ok((lease, due)) = tokio::task::spawn_blocking(move || {
            let due = runs.with_runtime(&lease, |runtime| {
                runtime.tick_for(&|id| held(&runs.jobs).contains_key(id))
            });
            (lease, due)
        })
        .await
        else {
            return;
        };
        let Ok(due) = due else { return };
        let mut spare = Some(lease);
        let mut refused = false;
        for turn in due {
            let lease = match spare.take() {
                Some(lease) => lease,
                None => reads.lease.clone().lock_owned().await,
            };
            let Some(job) = held(&self.jobs).remove(&turn.id) else {
                continue;
            };
            let why = self.refusal(&lease, &job.bot).or_else(|| {
                (!reads.app.desktop.link_commands().lets(job.cloud, &job.peer))
                    .then(|| run::engine_refusal(job.cloud, &job.place))
            });
            let thread = job.thread.clone();
            let target = TurnTarget {
                bot_id: job.bot.clone(),
                thread: job.thread.clone(),
            };
            held(&self.running).insert(
                thread.clone(),
                Running {
                    job: Job {
                        handoff: job.handoff.clone(),
                        from: job.from.clone(),
                        place: job.place.clone(),
                        peer: job.peer.clone(),
                        cloud: job.cloud,
                        bot: job.bot.clone(),
                        thread: job.thread.clone(),
                        text: String::new(),
                    },
                    child: turn.id.clone(),
                },
            );
            let failed = if let Some(words) = why {
                drop(lease);
                Some(words)
            } else {
                let response = turns.dispatch.clone().start(
                    turns.writes.clone(),
                    lease,
                    target,
                    TurnText {
                        text: job.text,
                        context: None,
                        line: None,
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
            };
            if let Some(words) = failed {
                let runs = self.clone();
                let (handoff, peer, child) = (job.handoff, job.peer, turn.id);
                Box::pin(runs.settle(handoff, peer, child, false, false, words)).await;
                refused = true;
            }
        }
        if refused {
            Box::pin(self.launch()).await;
        }
    }

    async fn ended(self: Arc<Self>, ended: Ended) {
        let found = held(&self.running).get(&ended.thread).map(|running| {
            (
                running.job.handoff.clone(),
                running.job.peer.clone(),
                running.child.clone(),
            )
        });
        let Some((handoff, peer, child)) = found else {
            return;
        };
        self.settle(handoff, peer, child, ended.ok, ended.stopped, ended.text)
            .await;
        self.launch().await;
    }

    /// The child's row ends, and the result of the hand-off goes to the place that asked.
    async fn settle(
        self: &Arc<Self>,
        handoff: String,
        peer: String,
        child: String,
        ok: bool,
        stopped: bool,
        text: String,
    ) {
        let Some(reads) = self.reads() else {
            return;
        };
        let lease = reads.lease.clone().lock_owned().await;
        let runs = self.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Err(cause) = runs.finish(
                &lease,
                (&handoff, &peer, &child),
                (ok, stopped, &text),
                None,
            ) {
                eprintln!("bot link: work {handoff} could not be ended: {cause}");
            }
        })
        .await;
    }

    fn finish(
        &self,
        lease: &WorkspaceLease,
        work: (&str, &str, &str),
        (ok, stopped, text): (bool, bool, &str),
        cancel: Option<(&str, &str)>,
    ) -> io::Result<()> {
        let (_, _, child) = work;
        self.with_runtime(lease, |runtime| {
            if let Some((thread, reason)) = cancel {
                runtime.cancel_direct(thread, reason)
            } else if stopped {
                runtime.stop_handoff(child).map(drop)
            } else {
                runtime.turn_ended(
                    child,
                    &TurnEnd {
                        ok,
                        text: frames::crossing(text),
                        stalled: false,
                        evidence: Some(json!({
                            "toolCalls": 0, "okToolCalls": 0,
                            "errors": if ok { json!([]) } else { json!([format!("error: {text}")]) },
                        })),
                    },
                )
            }
        })?;
        let done = self.record_done(lease, work);
        held(&self.running).retain(|_, running| running.child != child);
        held(&self.jobs).remove(child);
        done
    }

    /// What the child ended with is kept on the hand-off, and its result goes to the place that asked.
    fn record_done(
        &self,
        lease: &WorkspaceLease,
        (handoff, peer, child): (&str, &str, &str),
    ) -> io::Result<()> {
        let Some(reads) = self.reads() else {
            return Ok(());
        };
        let Read::Link(mut state) = facts(&reads, lease)?.state else {
            return Ok(());
        };
        let Some(row) = self.with_runtime(lease, |runtime| runtime.store().get(child))? else {
            return Ok(());
        };
        let Some(work) = state["work"]
            .get_mut(handoff)
            .filter(|work| work["peer"] == peer)
        else {
            return Ok(());
        };
        if work.get("done").is_some() {
            return Ok(());
        }
        let mut done = json!({"ok": text_of(&row, "status") == "completed"});
        if let Some(outcome) = row.get("outcome") {
            done["outcome"] = outcome.clone();
        }
        work["done"] = done;
        let work = work.clone();
        store(lease, Some(&state))?;
        let child_text = |id: &str| self.child_result(lease, id);
        if let Some(frame) = frames::result_frame(handoff, &work, &child_text) {
            self.say(&reads, &state, peer, frame);
        }
        Ok(())
    }

    /// Before a place is spoken to: the bots it is told of are the ones offered now, and work cut by a restart has ended.
    pub(super) fn prepare(
        self: &Arc<Self>,
        lease: &WorkspaceLease,
        live: &Live,
        state: &mut Map<String, Value>,
        key: &str,
    ) -> io::Result<bool> {
        self.offer(lease, live);
        let changed = self.settle_cut(lease, state, key)?;
        if changed || !self.looked.swap(true, std::sync::atomic::Ordering::Relaxed) {
            let runs = self.clone();
            tokio::spawn(async move { runs.launch().await });
        }
        if live.bots_changed(key) {
            live.hello(state, key);
        }
        Ok(changed)
    }

    /// Work that was running when this process ended does not run again: it ends here and the place that asked is told.
    fn settle_cut(
        &self,
        lease: &WorkspaceLease,
        state: &mut Map<String, Value>,
        key: &str,
    ) -> io::Result<bool> {
        let Some(reads) = self.reads() else {
            return Ok(false);
        };
        let cut: Vec<(String, String)> = state["work"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(id, work)| {
                work["peer"] == key
                    && work.get("done").is_none()
                    && !held(&self.accepting).contains(*id)
            })
            .filter_map(|(id, work)| Some((id.clone(), work["child"].as_str()?.to_owned())))
            .filter(|(_, child)| {
                !held(&self.jobs).contains_key(child)
                    && !held(&self.running)
                        .values()
                        .any(|running| running.child == *child)
            })
            .collect();
        for (id, child) in &cut {
            self.with_runtime(lease, |runtime| runtime.interrupted(child, CUT))?;
            let Some(row) = self.with_runtime(lease, |runtime| runtime.store().get(child))? else {
                continue;
            };
            let mut done = json!({"ok": text_of(&row, "status") == "completed"});
            if let Some(outcome) = row.get("outcome") {
                done["outcome"] = outcome.clone();
            }
            state["work"][id]["done"] = done;
            let child_text = |one: &str| self.child_result(lease, one);
            if let Some(frame) = frames::result_frame(id, &state["work"][id], &child_text) {
                self.say(&reads, state, key, frame);
            }
        }
        Ok(!cut.is_empty())
    }

    /// The place that asked stopped these hand-offs, or the link to it ended: they stop here too.
    pub(super) fn stop(self: &Arc<Self>, peer: &str, only: Option<Vec<String>>) {
        let (runs, peer) = (self.clone(), peer.to_owned());
        tokio::spawn(async move { runs.stopped(Some(&peer), only).await });
    }

    pub(super) fn stop_all(self: &Arc<Self>) {
        let runs = self.clone();
        tokio::spawn(async move { runs.stopped(None, None).await });
    }

    async fn stopped(self: Arc<Self>, peer: Option<&str>, only: Option<Vec<String>>) {
        let (Some(reads), Some(turns)) = (self.reads(), self.turns()) else {
            return;
        };
        // Taken first: a turn that starts meanwhile would be missed.
        let lease = reads.lease.clone().lock_owned().await;
        let live: Vec<(String, String, String, String, String, String)> = {
            let wanted = |one: &str, handoff: &str| {
                peer.is_none_or(|peer| one == peer)
                    && only
                        .as_ref()
                        .is_none_or(|ids| ids.iter().any(|id| id == handoff))
            };
            let why = |job: &Job| {
                if only.is_some() {
                    format!(
                        "Stopped by {}",
                        if job.from.is_empty() {
                            "the requester"
                        } else {
                            &job.from
                        }
                    )
                } else {
                    format!(
                        "The link to {} was turned off, so this work was stopped.",
                        job.place
                    )
                }
            };
            let mut all: Vec<_> = held(&self.running)
                .values()
                .filter(|one| wanted(&one.job.peer, &one.job.handoff))
                .map(|one| {
                    (
                        one.job.handoff.clone(),
                        one.child.clone(),
                        one.job.bot.clone(),
                        one.job.thread.clone(),
                        one.job.peer.clone(),
                        why(&one.job),
                    )
                })
                .collect();
            all.extend(
                held(&self.jobs)
                    .iter()
                    .filter(|(_, one)| wanted(&one.peer, &one.handoff))
                    .map(|(child, one)| {
                        (
                            one.handoff.clone(),
                            child.clone(),
                            String::new(),
                            String::new(),
                            one.peer.clone(),
                            why(one),
                        )
                    }),
            );
            all
        };
        let runs = self.clone();
        let handoffs: Vec<(String, String, String, String)> = live
            .iter()
            .map(|one| (one.0.clone(), one.1.clone(), one.4.clone(), one.5.clone()))
            .collect();
        let _ = tokio::task::spawn_blocking(move || {
            for (handoff, child, from, reason) in &handoffs {
                let root = run::root(handoff);
                if let Err(cause) = runs.finish(
                    &lease,
                    (handoff, from, child),
                    (false, true, ""),
                    Some((&root, reason)),
                ) {
                    eprintln!("bot link: work {handoff} could not be stopped: {cause}");
                }
            }
        })
        .await;
        for (_, _, bot, thread, _, _) in &live {
            if !bot.is_empty() {
                turns.dispatch.stop_thread(&turns.writes, bot, thread).await;
            }
        }
        self.launch().await;
    }
}
