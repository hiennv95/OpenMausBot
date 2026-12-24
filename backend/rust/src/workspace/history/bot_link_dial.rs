//! This place asking another (pinned Node server/bot-link/dial.ts and routes/bot-link.ts): one task for each server or
//! computer the owner linked, an exchange after another, each held open there until it has something to say. A link made
//! by `PUT /api/bot-link` is asked from then on, and again after a restart. Nothing is asked of a place no owner linked.
//!
//! The workspace is held only while a record is read or written, never while a request waits. A hand-off that comes over
//! a link this place asked is refused with a kept result, as on the accepting side (frames.rs).
use super::bot_link_local::{Facts, store, with_lease};
use super::bot_link_sync::{SEEN_WRITE_MS, entry};
use super::{FixtureRouter, History, LeaseMutex, ReadSlots, Reads, WorkspaceLease};
use omb_backend::bot_link::{self, Read, dial, frames};
use serde_json::{Map, Value, json};
use std::io;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::task::AbortHandle;

const FIRST_RETRY: Duration = Duration::from_secs(1);
const MAX_RETRY: Duration = Duration::from_secs(60);
const SEEN: Duration = Duration::from_millis(45_000);

#[derive(Default)]
pub(super) struct Dial {
    task: Option<AbortHandle>,
    needs_pairing: bool,
    changed: bool,
    released: bool,
}

impl super::bot_link_sync::Live {
    fn dial(&self, key: &str, set: impl FnOnce(&mut Dial)) {
        set(self
            .dials
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(key.to_owned())
            .or_default());
    }

    fn online_now(&self, key: &str, online: bool) {
        if let Some(peer) = self.peers().get_mut(key) {
            peer.online_until = online.then(|| Instant::now() + SEEN);
        }
    }

    /// Asking one place ends: the task stops and what it learned goes.
    pub(super) fn stop_dial(&self, key: &str) {
        let gone = self
            .dials
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(key);
        if let Some(task) = gone.and_then(|one| one.task) {
            task.abort();
        }
        self.forget(Some(key));
    }
}

/// What the app reads of one link this place asks (Node's `dialer.state()`), beside the record's own words.
fn extras(live: &super::bot_link_sync::Live, key: &str, tunnel: bool) -> Map<String, Value> {
    let dials = live
        .dials
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let one = dials.get(key);
    let mut out = Map::new();
    out.insert("asleep".into(), Value::Bool(false));
    out.insert(
        "needsPairing".into(),
        Value::Bool(one.is_some_and(|one| one.needs_pairing)),
    );
    if tunnel {
        out.insert(
            "held".into(),
            Value::Bool(!one.is_some_and(|one| one.released)),
        );
    }
    if one.is_some_and(|one| one.changed) {
        out.insert("changed".into(), Value::Bool(true));
    }
    out
}

/// `GET /api/bot-link` for a record: its status, with what each place this one asks has learned.
pub(super) fn status(state: &Map<String, Value>, live: &super::bot_link_sync::Live) -> Value {
    let mut status = bot_link::status(state, &|key| live.online(key));
    if state["role"] == "dialer" {
        status["running"] = Value::Bool(false);
        status["asleep"] = Value::Bool(false);
        status["needsPairing"] = Value::Bool(false);
    }
    if let Some(links) = status["links"].as_array_mut() {
        for link in links {
            if link["role"] != "dialer" {
                continue;
            }
            let key = link["key"].as_str().unwrap_or_default().to_owned();
            let tunnel = link.get("via").is_some();
            if let Some(link) = link.as_object_mut() {
                link.extend(extras(live, &key, tunnel));
            }
        }
    }
    status
}

/// Where to ask one place, as the record has it, and who it must be.
struct Plan {
    origin: String,
    token: String,
    identity: String,
}

fn plan(facts: &Facts, key: &str) -> Option<Plan> {
    let Read::Link(state) = &facts.state else {
        return None;
    };
    if !bot_link::asks(state, key) {
        return None;
    }
    let link = &state["links"][key];
    Some(Plan {
        origin: link["origin"].as_str()?.to_owned(),
        token: link["token"].as_str()?.to_owned(),
        identity: link["place"]["id"].as_str()?.to_owned(),
    })
}

enum Next {
    Again,
    Stop,
}

struct Session {
    fresh: bool,
    id: String,
    ack: u64,
    retry: Duration,
}

fn jitter(wait: Duration) -> Duration {
    let fraction = (uuid::Uuid::new_v4().as_u128() % 1000) as f64 / 1000.0;
    wait.mul_f64(0.75 + fraction / 2.0)
}

/// What a task that asks a place keeps of the server: it never keeps the workspace held past the server's own routes.
pub(super) struct Asker {
    app: FixtureRouter,
    history: Arc<History>,
    lease: Weak<LeaseMutex<WorkspaceLease>>,
    slots: ReadSlots,
    asset_slots: ReadSlots,
    link: Arc<super::bot_link_sync::Live>,
    moves: Arc<omb_backend::cloud_send::moves::Moves>,
}

impl Asker {
    pub(super) fn new(reads: &Reads) -> Self {
        Self {
            app: FixtureRouter {
                snapshot_history: None,
                ..reads.app.clone()
            },
            history: reads.history.clone(),
            lease: Arc::downgrade(&reads.lease),
            slots: reads.slots.clone(),
            asset_slots: reads.asset_slots.clone(),
            link: reads.link.clone(),
            moves: reads.moves.clone(),
        }
    }

    pub(super) fn reads(&self) -> Option<Reads> {
        Some(Reads {
            app: self.app.clone(),
            history: self.history.clone(),
            lease: self.lease.upgrade()?,
            slots: self.slots.clone(),
            asset_slots: self.asset_slots.clone(),
            link: self.link.clone(),
            moves: self.moves.clone(),
        })
    }

    async fn with_lease<T, F>(&self, act: F) -> Result<T, String>
    where
        T: Send + 'static,
        F: FnOnce(&WorkspaceLease, Facts) -> io::Result<T> + Send + 'static,
    {
        let reads = self.reads().ok_or("this server is stopping")?;
        with_lease(&reads, act)
            .await
            .map_err(|_| "its record could not be read or kept".to_owned())
    }
}

async fn run(asker: Asker, key: String) {
    let mut session = Session {
        fresh: true,
        id: String::new(),
        ack: 0,
        retry: FIRST_RETRY,
    };
    loop {
        match exchange(&asker, &key, &mut session).await {
            Ok(Next::Again) => {}
            Ok(Next::Stop) => return,
            Err(_) if asker.lease.strong_count() == 0 => return,
            Err(why) => {
                asker.link.online_now(&key, false);
                session.fresh = true;
                eprintln!(
                    "bot link: the other place could not be reached ({why}); trying again in {} s",
                    session.retry.as_secs()
                );
                tokio::time::sleep(jitter(session.retry)).await;
                session.retry = (session.retry * 2).min(MAX_RETRY);
            }
        }
    }
}

/// A new session: each side sends again what the other has not acknowledged.
fn begin(
    lease: &omb_backend::workspace_lease::WorkspaceLease,
    facts: Facts,
    key: &str,
) -> io::Result<bool> {
    let Read::Link(mut state) = facts.state else {
        return Ok(false);
    };
    if !bot_link::asks(&state, key) {
        return Ok(false);
    }
    let live = &facts.live;
    let now = crate::workspace::now_ms()?;
    let level = state["links"][key]["level"]
        .as_u64()
        .map_or(1, |level| level.min(3) as u8);
    entry(&mut live.peers(), key, level).outbox.clear();
    if let Some(runs) = &facts.runs {
        runs.prepare(lease, live, &mut state, key)?;
    }
    live.hello(&state, key);
    let child = |id: &str| {
        facts
            .runs
            .as_ref()
            .and_then(|runs| runs.child_result(lease, id))
    };
    for frame in frames::unacknowledged(&state, key, &child) {
        live.send(key, level, frame);
    }
    if frames::prune(&mut state, now) {
        store(lease, Some(&state))?;
    }
    super::bot_link_file::sweep(lease.directory(), now);
    Ok(true)
}

/// What the other place said, taken in: it is online, what it reads, and each frame.
fn settle(
    lease: &omb_backend::workspace_lease::WorkspaceLease,
    facts: Facts,
    key: &str,
    level: u8,
    news: &[Value],
) -> io::Result<Next> {
    let Read::Link(mut state) = facts.state else {
        return Ok(Next::Stop);
    };
    if !bot_link::asks(&state, key) {
        return Ok(Next::Stop);
    }
    let live = &facts.live;
    let now = crate::workspace::now_ms()?;
    let mut changed = false;
    live.online_now(key, true);
    if now as f64 - state["links"][key]["seenAt"].as_f64().unwrap_or(0.0) > SEEN_WRITE_MS as f64 {
        state["links"][key]["seenAt"] = Value::from(now);
        changed = true;
    }
    if let Some(runs) = &facts.runs {
        changed |= runs.prepare(lease, live, &mut state, key)?;
    }
    let moved = {
        let mut all = live.peers();
        let peer = entry(&mut all, key, level);
        peer.level = level;
        peer.told
            .is_some_and(|told| level > told || (told >= 3 && level < 3))
    };
    if state["links"][key].get("level").and_then(Value::as_u64) != Some(u64::from(level)) {
        state["links"][key]["level"] = Value::from(level);
        changed = true;
    }
    if moved {
        live.hello(&state, key);
    }
    let (more, left) = super::bot_link_sync::apply(
        lease,
        live,
        &facts.runs,
        &mut state,
        (key, level, true),
        news,
    )?;
    changed |= more;
    if left {
        end(lease, live, &state, key)?;
        return Ok(Next::Stop);
    }
    if changed {
        store(lease, Some(&state))?;
    }
    Ok(Next::Again)
}

/// The link to one place this one asks ends, here or there: its record, files and task go; the others stay.
pub(super) fn end(
    lease: &omb_backend::workspace_lease::WorkspaceLease,
    live: &super::bot_link_sync::Live,
    state: &Map<String, Value>,
    key: &str,
) -> io::Result<Option<Map<String, Value>>> {
    let Some(off) = bot_link::end_dial(state, key) else {
        return Ok(Some(state.clone()));
    };
    store(lease, off.state.as_ref())?;
    super::bot_link_file::remove_spool(lease.directory(), (!off.spool_all).then_some(key));
    live.stop_dial(key);
    Ok(off.state)
}

fn carries_work(sending: &[Value]) -> bool {
    sending.iter().any(|entry| {
        matches!(
            entry["frame"]["t"].as_str(),
            Some("handoff" | "result" | "cancel")
        )
    })
}

async fn exchange(asker: &Asker, key: &str, session: &mut Session) -> Result<Next, String> {
    let live = &asker.link;
    let asked = key.to_owned();
    let Some(plan) = asker
        .with_lease(move |_, facts| Ok(plan(&facts, &asked)))
        .await?
    else {
        return Ok(Next::Stop);
    };
    if session.fresh {
        let said = dial::identity(&plan.origin).await?;
        if said != plan.identity {
            live.dial(key, |one| {
                one.changed = true;
                one.needs_pairing = true;
            });
            live.online_now(key, false);
            eprintln!(
                "bot link: the place at this link's address is not the one it was made with; nothing is sent to it"
            );
            return Ok(Next::Stop);
        }
        let asked = key.to_owned();
        let linked = asker
            .with_lease(move |lease, facts| begin(lease, facts, &asked))
            .await?;
        if !linked {
            return Ok(Next::Stop);
        }
        session.ack = 0;
    }
    let sending = live.outgoing(key, 0);
    let wait = if sending.is_empty() && !session.fresh {
        dial::HOLD_MS
    } else {
        0
    };
    let foreground = carries_work(&sending);
    let last = sending
        .last()
        .and_then(|entry| entry["seq"].as_u64())
        .unwrap_or(0);
    let body = json!({
        "fresh": session.fresh, "ack": session.ack,
        "frames": sending.iter().map(|entry| entry["frame"].clone()).collect::<Vec<_>>(),
        "wait": wait,
    });
    let request = dial::sync(&plan.origin, &plan.token, &body, wait, foreground);
    tokio::pin!(request);
    let synced = loop {
        let changed = live.changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        tokio::select! {
            reply = &mut request => break reply,
            () = &mut changed, if wait > 0 => {
                if live.has_outgoing(key, 0) {
                    return Ok(Next::Again);
                }
            }
        }
    };
    let (answer, level) = match synced? {
        dial::Synced::NeedsPairing => {
            live.dial(key, |one| one.needs_pairing = true);
            live.online_now(key, false);
            return Ok(Next::Stop);
        }
        dial::Synced::Answer { answer, level } => (answer, level),
    };
    live.outgoing(key, last);
    if answer.session != session.id {
        let restarted = !session.id.is_empty();
        session.id = answer.session;
        session.ack = 0;
        if restarted && !session.fresh {
            session.fresh = true;
            return Ok(Next::Again);
        }
    }
    session.fresh = false;
    session.retry = FIRST_RETRY;
    let news: Vec<(u64, Value)> = answer
        .frames
        .into_iter()
        .filter(|(seq, _)| *seq > session.ack)
        .collect();
    let top = news.iter().map(|(seq, _)| *seq).max();
    let (asked, raw) = (
        key.to_owned(),
        news.into_iter().map(|(_, frame)| frame).collect::<Vec<_>>(),
    );
    let next = asker
        .with_lease(move |lease, facts| settle(lease, facts, &asked, level, &raw))
        .await?;
    session.ack = session.ack.max(top.unwrap_or(0));
    Ok(next)
}

/// Asks one place from now on (again from the start when it is asked already).
pub(super) fn start(reads: &Reads, key: &str, released: bool) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let live = &reads.link;
    let task = runtime
        .spawn(run(Asker::new(reads), key.to_owned()))
        .abort_handle();
    let old = {
        let mut dials = live
            .dials
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let one = dials.entry(key.to_owned()).or_default();
        one.needs_pairing = false;
        one.changed = false;
        one.released = released || one.released;
        one.task.replace(task)
    };
    if let Some(old) = old {
        old.abort();
    }
}

/// An SSH tunnel's link is asked only while the app says its tunnel is up.
pub(super) fn tunnel(reads: &Reads, key: &str, up: bool) {
    if up {
        let (was, running) = reads
            .link
            .dials
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(key)
            .map_or((false, false), |one| (one.released, one.task.is_some()));
        if !was || !running {
            start(reads, key, true);
        }
        return;
    }
    let held = reads
        .link
        .dials
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get_mut(key)
        .map(|one| {
            one.released = false;
            one.task.take()
        });
    if let Some(Some(task)) = held {
        task.abort();
    }
    reads.link.online_now(key, false);
}

/// Once the server is up: each link the record holds is asked at once, but a tunnel's waits for the app to say it is up.
pub(super) fn resume(reads: &Reads) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let asker = Asker::new(reads);
    runtime.spawn(async move {
        asker.app.workspace.listening.notified().await;
        let Some(reads) = asker.reads() else {
            return;
        };
        let found = with_lease(&reads, |_, facts| {
            Ok(match &facts.state {
                Read::Link(state) => state
                    .get("links")
                    .and_then(Value::as_object)
                    .into_iter()
                    .flatten()
                    .filter(|(_, link)| link["role"] == "dialer" && link.get("via").is_none())
                    .map(|(key, _)| key.clone())
                    .collect(),
                _ => Vec::<String>::new(),
            })
        })
        .await
        .unwrap_or_default();
        for key in found {
            start(&reads, &key, false);
        }
    });
}

/// Links that ended without their place being told are told now, off the request: each is forgotten once the place
/// answers ok, 401 or 403 (Node's `tellEnded`).
pub(super) async fn tell_ended(reads: &Reads, origin: &str) {
    let wanted = origin.to_owned();
    let Ok(listed) = super::bot_link_local::with_lease(reads, move |_, facts| {
        Ok(facts
            .ended
            .iter()
            .filter(|ended| ended.origin == wanted)
            .map(|ended| ended.token.0.clone())
            .collect::<Vec<_>>())
    })
    .await
    else {
        return;
    };
    let mut told = Vec::new();
    for token in listed {
        if dial::bye(origin, &token).await {
            told.push(token);
        }
    }
    if told.is_empty() {
        return;
    }
    let _ = super::bot_link_local::with_lease(reads, move |lease, _| {
        super::bot_link_local::forget_ended(lease, &told)
    })
    .await;
}
