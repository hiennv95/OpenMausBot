//! The entry that starts a bot's turn for something other than a person's message: a webhook delivery, and the test
//! button. Pinned Node server/routines.ts `tick` starts the run; its `handleRuntimeEvent` settles it.
use super::claude_dispatch::{Dispatch, Ended};
use super::history::bot_turn_refusal;
use super::turn_target::{TurnTarget, hold_message};
use super::turn_text::TurnText;
use super::writable::{ConversationWrites, task_create};
use crate::desktop::Desktop;
use omb_backend::routines::schedule::Refused;
use omb_backend::routines::store::{Routines, WebhookRun};
use omb_backend::webhooks::{Pending, RunBook, Webhooks};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::sync::{Mutex, OwnedMutexGuard};

mod notice;

use notice::{Kind, Reply};

pub(super) type Held<T> = Arc<Mutex<Option<Result<T, Refused>>>>;

const NOT_ASK: &str = "This bot is not at the Ask level, and while upstream issue 9726 is open this backend runs an automation only for a bot that asks before it acts, so the run was not started.";
const GONE: &str = "The assigned MAUS no longer exists";
const RESTARTED: &str = "OpenMausBot restarted while this routine was running";
const NOT_RUN: &str = "This bot could not take the work now, so the run was not started.";
const UNREADABLE: &str = "This bot's pause state could not be read, so the run was not started.";
const OUTPUT_MAX: usize = 2_000;
/// An occurrence found later than this is missed, not run.
const CATCH_UP_MS: f64 = 12.0 * 60.0 * 60_000.0;

struct Turns {
    writes: ConversationWrites,
    dispatch: Dispatch,
}

/// The run book the webhooks read: the receipts and the unfinished runs of `routines.json`.
pub(super) struct Book<'a>(pub Option<&'a Routines>, pub f64);

impl RunBook for Book<'_> {
    fn receipt(&self, webhook: &str, delivery: &str) -> Option<String> {
        self.0?.receipt_of(webhook, delivery, self.1)
    }
    fn unfinished(&self, webhook: &str) -> usize {
        self.0.map_or(0, |routines| routines.unfinished(webhook))
    }
}

pub(super) struct Automation {
    pub(super) routines: Held<Routines>,
    pub(super) hooks: Held<Webhooks>,
    pub(super) routines_seen: AtomicU64,
    pub(super) hooks_seen: AtomicU64,
    lease: Arc<Mutex<WorkspaceLease>>,
    pub(super) desktop: Arc<Desktop>,
    turns: StdMutex<Option<Arc<Turns>>>,
    /// The conversation each started run works in, with the run.
    running: StdMutex<HashMap<String, String>>,
}

fn held<T>(lock: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    lock.lock().expect("automation lock")
}

/// Forgets a store a move rewrote on disk; called with the workspace lease held, as the move's own write is.
pub(super) fn drop_stale<T>(seen: &AtomicU64, store: &mut Option<T>) {
    let stamped = omb_backend::cloud_send::automations::stamped();
    if seen.swap(stamped, Ordering::SeqCst) != stamped {
        *store = None;
    }
}

fn now_ms() -> f64 {
    super::now_ms().unwrap_or(0) as f64
}

impl Automation {
    pub(super) fn new(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Arc<Self> {
        Arc::new(Self {
            routines: Arc::default(),
            hooks: Arc::default(),
            routines_seen: AtomicU64::new(0),
            hooks_seen: AtomicU64::new(0),
            lease,
            desktop,
            turns: StdMutex::new(None),
            running: StdMutex::default(),
        })
    }

    /// Turns run only when the server was started with them on.
    pub(super) fn enabled(&self) -> bool {
        held(&self.turns).is_some()
    }

    pub(super) fn bind_turns(self: &Arc<Self>, writes: ConversationWrites, dispatch: Dispatch) {
        let turns = Arc::new(Turns {
            writes,
            dispatch: dispatch.clone(),
        });
        let mut stopping = turns.writes.app.stopping.clone();
        if held(&self.turns).replace(turns).is_none() {
            let timer = self.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
                loop {
                    tokio::select! {
                        _ = stopping.changed() => break,
                        _ = tick.tick() => timer.clone().pump().await,
                    }
                }
                held(&timer.turns).take();
            });
            let this = self.clone();
            dispatch.on_ended(Arc::new(move |ended| {
                let this = this.clone();
                tokio::spawn(async move { this.ended(ended).await });
            }));
        }
        self.kick();
    }

    /// Starts what is queued, after the caller let go of the stores.
    pub(super) fn kick(self: &Arc<Self>) {
        if self.enabled() {
            tokio::spawn(self.clone().pump());
        }
    }

    /// A delivery that cleared its checks becomes a queued run, and the receipt that answers a retry is written with it.
    pub(super) fn admit(
        &self,
        store: &mut Option<Result<Routines, Refused>>,
        lease: &WorkspaceLease,
        pending: &Pending,
    ) -> Result<String, Refused> {
        if let Some(words) = bot_turn_refusal(lease, bot_of(&pending.webhook))
            .map_err(|_| Refused::Status(500, UNREADABLE.into()))?
        {
            return Err(Refused::Status(409, words));
        }
        let routines = super::routines::ensure(store, lease, self, pending.now)
            .map_err(|_| Refused::Status(500, "routines.json could not be read".into()))??;
        let id = uuid::Uuid::new_v4().to_string();
        let before = routines.fingerprint();
        let run = routines.enqueue_webhook(
            &WebhookRun {
                webhook: text(&pending.webhook, "id"),
                name: text(&pending.webhook, "name"),
                prompt: &pending.prompt,
                bot: bot_of(&pending.webhook),
                delivery: &pending.delivery_id,
                received_at: pending.now,
                results_thread: None,
                by_person: pending.by_person,
            },
            id,
            pending.now,
        )?;
        super::routines::save(lease, routines, &before, pending.now)
            .map_err(|_| Refused::Status(500, "routines.json could not be saved".into()))?;
        Ok(run)
    }

    /// Changes a bot's task row the way the server's own bookkeeping does and tells those who watch it.
    fn change_task(
        &self,
        turns: &Turns,
        lease: &WorkspaceLease,
        (bot, thread): (&str, &str),
        (key, value): (&str, Value),
    ) {
        let mut fields = serde_json::Map::new();
        fields.insert(key.into(), value.clone());
        if let Err(cause) = omb_backend::registry::patch_bot_thread(lease, bot, thread, &fields) {
            eprintln!("automation: a task was not saved: {cause}");
            return;
        }
        if let Some(mut stored) = turns.writes.writable.stored() {
            stored.set_task_fields(bot, thread, &fields);
        }
        let workspace = &turns.writes.app.workspace;
        let mut state = workspace.state.lock().expect("workspace lock");
        let Some(task) = state.snapshot["bots"]
            .as_array_mut()
            .into_iter()
            .flatten()
            .find(|one| one["id"] == bot)
            .and_then(|bot| bot["tasks"].as_array_mut())
            .and_then(|tasks| tasks.iter_mut().find(|task| task["threadId"] == thread))
        else {
            return;
        };
        task[key] = value;
        let whole = state.snapshot["bots"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|one| one["id"] == bot)
            .map(super::writable::settings);
        if let Some(whole) = whole {
            super::writable::publish_task_change(workspace, &mut state, &whole, thread);
        }
    }

    /// `onRunFailed`: the person hears that a routine or an event's run failed.
    fn tell_failed(&self, turns: &Turns, lease: &WorkspaceLease, run: &Value, error: &str) {
        let Some(bot) = bot_in(turns, text(run, "botId")) else {
            return;
        };
        let thread = run["threadId"]
            .as_str()
            .or_else(|| bot["threadId"].as_str())
            .unwrap_or("");
        notice::send(
            turns,
            lease,
            Kind::RoutineFailed,
            &bot,
            thread,
            &format!("{}: {error}", text(run, "routineName")),
            (false, None),
        );
    }

    /// `runNow`: a queued run of a routine this backend can run, reporting where the routine last did, else in the bot's
    /// main chat.
    pub(super) fn run_now(
        &self,
        routines: &mut Routines,
        lease: &WorkspaceLease,
        id: &str,
        now: f64,
    ) -> Result<Value, Refused> {
        self.queue(routines, lease, id, (now, now, true))
    }

    fn queue(
        &self,
        routines: &mut Routines,
        lease: &WorkspaceLease,
        id: &str,
        (scheduled_for, now, manual): (f64, f64, bool),
    ) -> Result<Value, Refused> {
        let turns = held(&self.turns).clone().ok_or(Refused::Unsupported(
            "a routine run, which needs OMB_CLAUDE_DISPATCH=1",
        ))?;
        let routine = routines
            .find(id)
            .ok_or_else(|| Refused::Status(404, "no such routine".into()))?
            .clone();
        if !Routines::runs_here(&routine) {
            return Err(Refused::Unsupported(
                "a routine run with continuity, files, access, delivery or a computer",
            ));
        }
        let wanted = routine.get("botId").cloned().unwrap_or_default();
        let bot = turns
            .writes
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock")
            .snapshot["bots"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|bot| bot["id"] == wanted)
            .cloned();
        let results = bot
            .as_ref()
            .filter(|bot| bot["hidden"] != true)
            .and_then(|bot| {
                let open = |thread: &&str| {
                    bot["tasks"].as_array().is_some_and(|tasks| {
                        tasks.iter().any(|task| {
                            task["threadId"] == *thread
                                && !task["archivedAt"].is_number()
                                && task.get("routineRunId").is_none()
                        })
                    })
                };
                let named = |key| routine.get(key).and_then(Value::as_str);
                named("resultsThreadId")
                    .filter(open)
                    .or_else(|| named("lastReportedThreadId").filter(open))
                    .or_else(|| bot["threadId"].as_str())
                    .map(str::to_owned)
            });
        let before = routines.fingerprint();
        let run = routines
            .enqueue_routine(
                id,
                uuid::Uuid::new_v4().to_string(),
                results.as_deref(),
                (scheduled_for, now, manual),
            )
            .ok_or_else(|| Refused::Status(404, "no such routine".into()))?;
        if !manual {
            let schedule = routines
                .find(id)
                .and_then(|routine| routine.get("schedule"))
                .cloned();
            let next = schedule.and_then(|schedule| {
                omb_backend::routines::schedule::next_occurrence(
                    &schedule,
                    scheduled_for,
                    &jiff::tz::TimeZone::system(),
                )
            });
            routines.used_up(id, next, now);
        }
        super::routines::save(lease, routines, &before, now)
            .map_err(|_| Refused::Status(500, "routines.json could not be saved".into()))?;
        Ok(run)
    }

    async fn pump(self: Arc<Self>) {
        let Some(turns) = held(&self.turns).clone() else {
            return;
        };
        loop {
            let mut store = self.routines.lock().await;
            let lease = self.lease.clone().lock_owned().await;
            let now = now_ms();
            let Ok(Ok(routines)) = super::routines::ensure(&mut store, &lease, &self, now) else {
                return;
            };
            if self.recover(&turns, routines, &lease, now) {
                continue;
            }
            if let Some((routine, at)) = routines.due(now).into_iter().next() {
                if now - at > CATCH_UP_MS {
                    if skip(routines, &lease, &routine, now).is_err() {
                        return;
                    }
                    continue;
                }
                if let Err(refusal) = self.queue(routines, &lease, &routine, (at, now, false)) {
                    eprintln!("automation: a due routine was not queued: {refusal:?}");
                    return;
                }
                continue;
            }
            let Some(run) = next(routines) else { return };
            self.start(&turns, routines, lease, run, now).await;
        }
    }

    /// Runs a previous process left unfinished cannot be taken up again.
    fn recover(
        &self,
        turns: &Turns,
        routines: &mut Routines,
        lease: &WorkspaceLease,
        now: f64,
    ) -> bool {
        let live = held(&self.running);
        let lost: Vec<String> = routines
            .runs
            .iter()
            .filter(|run| matches!(run["status"].as_str(), Some("running" | "waiting")))
            .filter(|run| !live.values().any(|id| run["id"] == id.as_str()))
            .filter_map(|run| run["id"].as_str().map(str::to_owned))
            .collect();
        drop(live);
        let before = routines.fingerprint();
        for id in &lost {
            routines.patch_run(
                id,
                json!({"status": "failed", "error": RESTARTED, "finishedAt": now}),
            );
        }
        if !lost.is_empty() {
            let _ = super::routines::save(lease, routines, &before, now);
        }
        for id in &lost {
            if let Some(run) = routines.run(id) {
                self.tell_failed(turns, lease, run, RESTARTED);
            }
        }
        !lost.is_empty()
    }

    async fn start(
        &self,
        turns: &Arc<Turns>,
        routines: &mut Routines,
        lease: OwnedMutexGuard<WorkspaceLease>,
        run: Value,
        now: f64,
    ) {
        let id = text(&run, "id").to_owned();
        let bot = text(&run, "botId").to_owned();
        let fail = |routines: &mut Routines, lease: &WorkspaceLease, words: &str| {
            let before = routines.fingerprint();
            routines.patch_run(
                &id,
                json!({"status": "failed", "error": words, "finishedAt": now}),
            );
            let _ = super::routines::save(lease, routines, &before, now);
            let failed = routines.run(&id).cloned().unwrap_or_default();
            self.tell_failed(turns, lease, &failed, words);
        };
        let found = bot_in(turns, &bot);
        let Some(found) = found.filter(|bot| bot["hidden"] != true) else {
            fail(routines, &lease, GONE);
            return;
        };
        let refusal = match bot_turn_refusal(&lease, &bot) {
            Ok(None) => hold_message(&turns.writes.app.workspace, &lease, &bot).map_err(|_| ()),
            Ok(words) => Ok(words),
            Err(_) => Err(()),
        };
        match refusal {
            Ok(None) => {}
            Ok(Some(words)) => {
                fail(routines, &lease, &words);
                return;
            }
            Err(()) => {
                fail(routines, &lease, UNREADABLE);
                return;
            }
        }
        if found["approvalMode"] != "ask" {
            fail(routines, &lease, NOT_ASK);
            return;
        }
        let name = text(&run, "routineName").to_owned();
        let (lease, results) = match run["resultsThreadId"].as_str() {
            Some(thread) => (lease, Some(thread.to_owned())),
            None => {
                self.results_thread(turns, routines, lease, &run, &found)
                    .await
            }
        };
        let Some(results) = results else {
            fail(routines, &lease, NOT_RUN);
            return;
        };
        let started = now_ms();
        let joined = (run["sameConversation"] == true)
            .then(|| {
                routines
                    .runs
                    .iter()
                    .rev()
                    .filter(|other| {
                        other["id"] != id.as_str()
                            && other["routineId"] == run["routineId"]
                            && other["botId"] == run["botId"]
                    })
                    .filter_map(|other| other["threadId"].as_str())
                    .find(|thread| {
                        found["tasks"].as_array().is_some_and(|tasks| {
                            tasks.iter().any(|task| task["threadId"] == *thread)
                        })
                    })
                    .map(str::to_owned)
            })
            .flatten();
        let joined_thread = joined.is_some();
        let (lease, thread) = match joined {
            Some(thread) => (lease, Some(thread)),
            None => {
                self.task(
                    turns,
                    lease,
                    &bot,
                    run_title(&name, started),
                    Some(id.clone()),
                )
                .await
            }
        };
        let Some(thread) = thread else {
            fail(routines, &lease, NOT_RUN);
            return;
        };
        if joined_thread {
            self.change_task(turns, &lease, (&bot, &thread), ("routineRunId", json!(id)));
        }
        let before = routines.fingerprint();
        routines.start_run(&id, &results, &thread, started);
        if super::routines::save(&lease, routines, &before, now).is_err() {
            return;
        }
        held(&self.running).insert(thread.clone(), id.clone());
        let response = turns.dispatch.clone().start_automated(
            turns.writes.clone(),
            lease,
            TurnTarget {
                bot_id: bot,
                thread: thread.clone(),
            },
            TurnText {
                text: prompt_of(&run),
                context: None,
                line: None,
                reply: None,
            },
        );
        if !response.status().is_success() && response.status() != axum::http::StatusCode::ACCEPTED
        {
            held(&self.running).remove(&thread);
            let lease = self.lease.clone().lock_owned().await;
            fail(routines, &lease, NOT_RUN);
        }
    }

    /// `automationDestinations.event`: the conversation an earlier run of this webhook reported in while it is still its own,
    /// else one of its own.
    async fn results_thread(
        &self,
        turns: &Arc<Turns>,
        routines: &Routines,
        lease: OwnedMutexGuard<WorkspaceLease>,
        run: &Value,
        bot: &Value,
    ) -> (OwnedMutexGuard<WorkspaceLease>, Option<String>) {
        let webhook = text(run, "webhookId");
        let history = || {
            routines
                .runs
                .iter()
                .rev()
                .filter(|other| other["webhookId"] == webhook && other["botId"] == run["botId"])
        };
        let earlier = history()
            .find(|other| other["report"]["state"] == "posted")
            .and_then(|other| other["report"]["threadId"].as_str())
            .or_else(|| history().find_map(|other| other["resultsThreadId"].as_str()));
        let name = text(run, "routineName");
        let own_title = format!("{name} · Results");
        let kept = earlier.filter(|thread| {
            bot["tasks"].as_array().is_some_and(|tasks| {
                tasks.iter().any(|task| {
                    task["threadId"] == *thread
                        && task.get("routineRunId").is_none()
                        && !task["archivedAt"].is_number()
                        && task["title"] == own_title.as_str()
                })
            })
        });
        match kept {
            Some(thread) => (lease, Some(thread.to_owned())),
            None => {
                self.task(turns, lease, text(run, "botId"), own_title, None)
                    .await
            }
        }
    }

    async fn task(
        &self,
        turns: &Arc<Turns>,
        lease: OwnedMutexGuard<WorkspaceLease>,
        bot: &str,
        title: String,
        run: Option<String>,
    ) -> (OwnedMutexGuard<WorkspaceLease>, Option<String>) {
        let writes = turns.writes.clone();
        let bot = bot.to_owned();
        tokio::task::spawn_blocking(move || {
            let mut held = lease;
            let response = task_create::persist_run(
                &writes,
                &mut held,
                &bot,
                task_create::NewTask {
                    title,
                    select: false,
                    approval: None,
                    send_id: None,
                    cwd: None,
                    project: None,
                    quiet: false,
                    start: None,
                    device: None,
                    opened_by: None,
                    thread_id: None,
                },
                run,
            );
            let thread = response.status().is_success().then(|| {
                let body = tokio::runtime::Handle::current()
                    .block_on(axum::body::to_bytes(response.into_body(), 1 << 20))
                    .ok()?;
                let made: Value = serde_json::from_slice(&body).ok()?;
                made["task"]["threadId"].as_str().map(str::to_owned)
            });
            (held, thread.flatten())
        })
        .await
        .expect("task creation")
    }

    async fn ended(self: Arc<Self>, ended: Ended) {
        let Some(id) = held(&self.running).get(&ended.thread).cloned() else {
            return;
        };
        let Some(turns) = held(&self.turns).clone() else {
            return;
        };
        {
            let mut hooks = self.hooks.lock().await;
            let mut store = self.routines.lock().await;
            let lease = self.lease.clone().lock_owned().await;
            let now = now_ms();
            drop_stale(&self.hooks_seen, &mut hooks);
            if let Ok(Ok(routines)) = super::routines::ensure(&mut store, &lease, &self, now) {
                self.settle(&turns, routines, &mut hooks, &lease, &id, &ended, now);
            }
            held(&self.running).remove(&ended.thread);
        }
        self.pump().await;
    }

    /// A report that needs the person marks its conversation unread; a finished one is announced.
    fn tell_reported(
        &self,
        turns: &Turns,
        lease: &WorkspaceLease,
        run: &Value,
        thread: &str,
        ok: bool,
        (said, question): (&Reply, Option<&str>),
    ) {
        let bot_id = text(run, "botId");
        if !ok || question.is_some() {
            self.change_task(turns, lease, (bot_id, thread), ("unread", json!(true)));
        }
        let (true, Reply::Said { text: words, .. }, Some(bot)) = (ok, said, bot_in(turns, bot_id))
        else {
            return;
        };
        let kind = if question.is_some() {
            Kind::Question
        } else {
            Kind::Done
        };
        notice::send(
            turns,
            lease,
            kind,
            &bot,
            thread,
            &format!(
                "{}: {}",
                text(run, "routineName"),
                question.unwrap_or(words)
            ),
            (run["triggerSource"] == "schedule", run["pushLine"].as_str()),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn settle(
        &self,
        turns: &Arc<Turns>,
        routines: &mut Routines,
        hooks: &mut Option<Result<Webhooks, Refused>>,
        lease: &WorkspaceLease,
        id: &str,
        ended: &Ended,
        now: f64,
    ) {
        let Some(run) = routines.run(id).cloned() else {
            return;
        };
        let reply = redact(ended.text.trim());
        let output: String = reply.chars().take(OUTPUT_MAX).collect();
        let mut fields = json!({
            "status": if ended.ok { "completed" } else if ended.stopped { "cancelled" } else { "failed" },
        });
        if !output.is_empty() {
            fields["output"] = json!(output);
        }
        if let Some(cost) = ended.cost {
            fields["cost"] = json!(cost);
        }
        fields["finishedAt"] = json!(now);
        let results = text(&run, "resultsThreadId").to_owned();
        let said = notice::read_reply(&reply);
        let quiet = ended.ok && said == Reply::Quiet;
        let question = match &said {
            Reply::Said { question, .. } if ended.ok => question.clone(),
            _ => None,
        };
        let posted = if ended.stopped {
            None
        } else if quiet {
            fields["report"] = json!({"state": "quiet"});
            None
        } else {
            let line = if ended.ok {
                match &said {
                    Reply::Said { text, .. } => text.clone(),
                    Reply::Quiet => String::new(),
                }
            } else {
                format!(
                    "This run didn't finish: {}",
                    if reply.is_empty() {
                        "The turn failed"
                    } else {
                        &reply
                    }
                )
            };
            let target = TurnTarget {
                bot_id: text(&run, "botId").to_owned(),
                thread: results.clone(),
            };
            let mut body = json!({
                "kind": "text", "text": line,
                "automation": {
                    "routineId": run["routineId"], "runId": id, "name": run["routineName"],
                    "trigger": run["triggerSource"], "executionThreadId": run["threadId"],
                    "scheduledFor": run["scheduledFor"],
                },
            });
            if !ended.ok {
                body["automation"]["failed"] = json!(true);
            } else if let Some(question) = &question {
                body["automation"]["needsYou"] = json!(true);
                body["automation"]["question"] = json!(question);
            }
            match turns
                .writes
                .writable
                .messages
                .append_activity(lease, &results, body)
            {
                Ok(row) => {
                    super::claude_dispatch::publish_row(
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
                        &row,
                        &row,
                    );
                    fields["report"] =
                        json!({"state": "posted", "threadId": results, "messageId": row["id"]});
                    Some(results.clone())
                }
                Err(cause) => {
                    eprintln!("automation: the report was not written: {cause}");
                    None
                }
            }
        };
        let before = routines.fingerprint();
        routines.patch_run(id, fields);
        if let Some(thread) = &posted
            && run["triggerSource"] != "webhook"
        {
            routines.remember_report(text(&run, "routineId"), thread);
        }
        let _ = super::routines::save(lease, routines, &before, now);
        if let Some(thread) = &posted {
            self.tell_reported(
                turns,
                lease,
                &run,
                thread,
                ended.ok,
                (&said, question.as_deref()),
            );
        }
        if !ended.ok && !ended.stopped {
            let error = if reply.is_empty() {
                "The turn failed"
            } else {
                &reply
            };
            self.tell_failed(turns, lease, &run, error);
        }
        if let (Some(thread), Some(Ok(hooks))) = (posted, hooks.as_mut())
            && let Some(webhook) = run["webhookId"].as_str()
            && hooks.remember_report(webhook, text(&run, "botId"), &thread)
            && let Ok(root) = lease.open_root()
        {
            let _ = super::webhooks::save(&root, hooks);
        }
    }
}

/// What the engine reads: a webhook run's text is whole already; a routine's gets the header that says to do it now.
fn prompt_of(run: &Value) -> String {
    let prompt = text(run, "prompt");
    if run["triggerSource"] == "webhook" {
        return prompt.to_owned();
    }
    let words: Vec<&str> = text(run, "routineName")
        .split(|c: char| c == '[' || c == ']' || c.is_whitespace())
        .filter(|word| !word.is_empty())
        .collect();
    let label = Value::from(words.join(" ")).to_string();
    let kind = if run["triggerSource"] == "schedule" {
        "Scheduled routine"
    } else {
        "Routine"
    };
    format!(
        "[{kind} {label} — do this now:]\nTrigger id: {}\n{prompt}",
        text(run, "routineId")
    )
}

/// A missed occurrence is passed over: the routine waits for the one after now, and none runs.
fn skip(
    routines: &mut Routines,
    lease: &WorkspaceLease,
    id: &str,
    now: f64,
) -> std::io::Result<()> {
    let next = routines
        .find(id)
        .and_then(|routine| routine.get("schedule"))
        .and_then(|schedule| {
            omb_backend::routines::schedule::next_occurrence(
                schedule,
                now,
                &jiff::tz::TimeZone::system(),
            )
        });
    let before = routines.fingerprint();
    routines.used_up(id, next, now);
    super::routines::save(lease, routines, &before, now)
}

fn bot_in(turns: &Turns, id: &str) -> Option<Value> {
    let state = turns
        .writes
        .app
        .workspace
        .state
        .lock()
        .expect("workspace lock");
    state.snapshot["bots"]
        .as_array()?
        .iter()
        .find(|bot| bot["id"] == id)
        .cloned()
}

fn next(routines: &Routines) -> Option<Value> {
    routines
        .runs
        .iter()
        .find(|run| {
            run["status"] == "queued"
                && !routines.runs.iter().any(|other| {
                    other["botId"] == run["botId"]
                        && other["routineId"] == run["routineId"]
                        && matches!(other["status"].as_str(), Some("running" | "waiting"))
                })
        })
        .cloned()
}

fn redact(text: &str) -> String {
    omb_backend::template_privacy::redact_credentials(text, &[])
}

fn run_title(name: &str, at: f64) -> String {
    let zone = jiff::tz::TimeZone::system();
    let stamp = jiff::Timestamp::from_millisecond(at as i64)
        .map(|at| {
            zone.to_datetime(at)
                .strftime("%b %-d, %-I:%M %p")
                .to_string()
        })
        .unwrap_or_default();
    let suffix = format!(" · {stamp}");
    let room = 80usize.saturating_sub(suffix.chars().count());
    let head: String = name.chars().take(room).collect();
    format!("{}{suffix}", head.trim_end())
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}

fn bot_of(webhook: &Value) -> &str {
    text(webhook, "botId")
}
