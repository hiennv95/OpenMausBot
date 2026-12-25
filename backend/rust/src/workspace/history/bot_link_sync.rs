//! The accepting side of `POST /api/bot-link/sync` (pinned Node server/routes/bot-link.ts and bot-link/link.ts): one
//! exchange with a place that asks this one, held open until there is something to say. The workspace is held only while
//! a record is read or written, never while a request waits.
use super::bot_link_local::{
    Facts, LINK_OFF, NOT_OWN, ends_when_shared, forbidden, json_body, store, unpair, with_lease,
};
use super::{Reads, error};
use axum::Json;
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use omb_backend::bot_link::{self, Read, frames};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

const LEVEL_HEADER: &str = bot_link::dial::LEVEL_HEADER;
const PROTOCOL_LEVEL: u8 = bot_link::dial::PROTOCOL_LEVEL;
const SEEN: Duration = Duration::from_millis(45_000);
pub(super) const SEEN_WRITE_MS: u64 = 60 * 60_000;
const EXCHANGE_BYTES: usize = 1_500_000;
const OUTBOX_MAX: usize = 2_000;
const BODY_MAX: usize = 4 * 1024 * 1024;

pub(super) struct Peer {
    pub(super) seq: u64,
    pub(super) outbox: Vec<(u64, Value)>,
    pub(super) level: u8,
    pub(super) told: Option<u8>,
    pub(super) online_until: Option<Instant>,
    hold: u64,
    /// The bots this place last told it of.
    bots: Option<String>,
}

/// What one workspace's link holds in memory: what waits to go to each place, and when it was last heard. Every place
/// is one that the record names, and a frame that waits is dropped when the place is unlinked.
pub(super) struct Live {
    peers: Mutex<HashMap<String, Peer>>,
    pub(super) changed: Notify,
    /// The places this one asks, by key: the task that asks each, and what it learned.
    pub(super) dials: Mutex<HashMap<String, super::bot_link_dial::Dial>>,
    /// Names this run of the link: a place that sees it change starts a new session.
    session: String,
    /// The bots this place offers to the others now, and the work it runs for them.
    offered: Mutex<Vec<Value>>,
    runs: std::sync::OnceLock<Arc<super::bot_link_run::Runs>>,
}

impl Default for Live {
    fn default() -> Self {
        Self {
            peers: Mutex::default(),
            changed: Notify::const_new(),
            dials: Mutex::default(),
            session: uuid::Uuid::new_v4().to_string(),
            offered: Mutex::default(),
            runs: std::sync::OnceLock::new(),
        }
    }
}

pub(super) fn entry<'a>(all: &'a mut HashMap<String, Peer>, key: &str, level: u8) -> &'a mut Peer {
    all.entry(key.to_owned()).or_insert(Peer {
        seq: 0,
        outbox: Vec::new(),
        level,
        told: None,
        online_until: None,
        hold: 0,
        bots: None,
    })
}

impl Live {
    pub(super) fn peers(&self) -> std::sync::MutexGuard<'_, HashMap<String, Peer>> {
        self.peers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(super) fn online(&self, key: &str) -> bool {
        self.peers()
            .get(key)
            .and_then(|peer| peer.online_until)
            .is_some_and(|until| until > Instant::now())
    }

    pub(super) fn bind(&self, runs: Arc<super::bot_link_run::Runs>) {
        let _ = self.runs.set(runs);
    }

    /// Sets the bots offered to the others; true when that is not what the place at `key` was last told.
    pub(super) fn offer(&self, bots: Vec<Value>) {
        *self
            .offered
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = bots;
    }

    fn offered(&self) -> Vec<Value> {
        self.offered
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// The place at `key` was told other bots than are offered now.
    pub(super) fn bots_changed(&self, key: &str) -> bool {
        let now = Value::Array(self.offered()).to_string();
        self.peers()
            .get(key)
            .is_some_and(|peer| peer.told.is_some() && peer.bots.as_deref() != Some(now.as_str()))
    }

    /// A place is unlinked here (all of them when none is named): what waited to go to it is dropped, held requests end
    /// and the work it handed over stops.
    pub(super) fn forget(&self, key: Option<&str>) {
        if let Some(runs) = self.runs.get() {
            match key {
                Some(key) => runs.stop(key, None),
                None => runs.stop_all(),
            }
        }
        match key {
            Some(key) => drop(self.peers().remove(key)),
            None => self.peers().clear(),
        }
        self.changed.notify_waiters();
    }

    /// A place was heard.
    pub(super) fn touch(&self, key: &str) {
        if let Some(peer) = self.peers().get_mut(key) {
            peer.online_until = Some(Instant::now() + SEEN);
        }
    }

    /// A place's sign-in was replaced: the requests held for the old one end.
    pub(super) fn wake(&self) {
        self.changed.notify_waiters();
    }

    /// A result that did its work goes by way of the files it returns.
    pub(super) fn send(&self, key: &str, level: u8, frame: Value) {
        match self.runs.get() {
            Some(runs) if frame["t"] == "result" && frame["ok"] == true => {
                runs.result_with_files(key, level, frame);
            }
            _ => self.queue(key, level, frame),
        }
    }

    pub(super) fn queue(&self, key: &str, level: u8, frame: Value) {
        let mut all = self.peers();
        let peer = entry(&mut all, key, level);
        peer.seq += 1;
        let seq = peer.seq;
        peer.outbox.push((seq, frame));
        if peer.outbox.len() > OUTBOX_MAX {
            let extra = peer.outbox.len() - OUTBOX_MAX;
            peer.outbox.drain(..extra);
        }
        drop(all);
        self.changed.notify_waiters();
    }

    pub(super) fn hello(&self, state: &Map<String, Value>, key: &str) {
        let bots = self.offered();
        let mut all = self.peers();
        let peer = entry(&mut all, key, 1);
        let level = peer.level;
        peer.told = Some(level);
        peer.bots = Some(Value::Array(bots.clone()).to_string());
        peer.outbox.retain(|(_, frame)| frame["t"] != "hello");
        let mut place = state["self"].clone();
        if level >= 3 {
            place["kind"] = Value::from("computer");
        }
        peer.seq += 1;
        let seq = peer.seq;
        peer.outbox
            .push((seq, json!({"t": "hello", "place": place, "bots": bots})));
        drop(all);
        self.changed.notify_waiters();
    }

    pub(super) fn has_outgoing(&self, key: &str, ack: u64) -> bool {
        self.peers()
            .get(key)
            .is_some_and(|peer| peer.outbox.iter().any(|(seq, _)| *seq > ack))
    }

    /// What waits to go after `ack`, as much as one exchange carries.
    pub(super) fn outgoing(&self, key: &str, ack: u64) -> Vec<Value> {
        let mut all = self.peers();
        let Some(peer) = all.get_mut(key) else {
            return Vec::new();
        };
        peer.outbox.retain(|(seq, _)| *seq > ack);
        let mut taken = Vec::new();
        let mut bytes = 0;
        for (seq, frame) in &peer.outbox {
            bytes += frame.to_string().len();
            if !taken.is_empty() && (bytes > EXCHANGE_BYTES || taken.len() >= 500) {
                break;
            }
            taken.push(json!({"seq": seq, "frame": frame}));
        }
        taken
    }

    /// Until the link has something to send, the wait ends, the place is unlinked or it asks again.
    async fn hold(&self, key: &str, ack: u64, wait: u64) {
        let mine = {
            let mut all = self.peers();
            let Some(peer) = all.get_mut(key) else {
                return;
            };
            peer.hold += 1;
            peer.hold
        };
        self.changed.notify_waiters();
        let deadline = tokio::time::sleep(Duration::from_millis(wait));
        tokio::pin!(deadline);
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let ready = self.peers().get(key).is_none_or(|peer| {
                peer.hold != mine || peer.outbox.iter().any(|(seq, _)| *seq > ack)
            });
            if ready {
                return;
            }
            tokio::select! {
                () = &mut changed => {}
                () = &mut deadline => return,
            }
        }
    }
}

fn level_of(headers: &HeaderMap) -> u8 {
    bot_link::dial::level_of(
        headers
            .get(LEVEL_HEADER)
            .and_then(|value| value.to_str().ok()),
    )
}

enum Step {
    Over(Response),
    Left,
    Linked(String),
}

fn receive(
    lease: &WorkspaceLease,
    reads: &Reads,
    facts: Facts,
    session: &str,
    level: u8,
    request: &bot_link::Sync,
) -> io::Result<Step> {
    let Read::Link(mut state) = facts.state else {
        return Ok(Step::Over(forbidden(LINK_OFF)));
    };
    let Some(key) = bot_link::peer_of_session(&state, session) else {
        return Ok(Step::Over(forbidden(LINK_OFF)));
    };
    let live = &reads.link;
    let sessions = reads.app.desktop.session_authority();
    live.peers().retain(|known, _| {
        state["peers"].get(known).is_some()
            || state
                .get("links")
                .is_some_and(|links| links.get(known).is_some())
    });
    if !facts.single {
        unpair(lease, live, sessions.as_ref(), &state, None)?;
        return Ok(Step::Over(forbidden(NOT_OWN)));
    }
    let now = crate::workspace::now_ms()?;
    let mut changed = false;
    let seen_at = state["peers"][&key]["seenAt"].as_f64().unwrap_or(0.0);
    entry(&mut live.peers(), &key, level).online_until = Some(Instant::now() + SEEN);
    if now as f64 - seen_at > SEEN_WRITE_MS as f64 {
        state["peers"][&key]["seenAt"] = Value::from(now);
        changed = true;
    }
    if let Some(runs) = &facts.runs {
        changed |= runs.prepare(lease, live, &mut state, &key)?;
    }
    let moved = {
        let mut all = live.peers();
        let peer = entry(&mut all, &key, level);
        peer.level = level;
        peer.told
            .is_some_and(|told| level > told || (told >= 3 && level < 3))
    };
    if state["peers"][&key].get("level").and_then(Value::as_u64) != Some(u64::from(level)) {
        state["peers"][&key]["level"] = Value::from(level);
        changed = true;
    }
    if moved {
        live.hello(&state, &key);
    }
    if request.fresh {
        if let Some(peer) = live.peers().get_mut(&key) {
            peer.outbox.clear();
        }
        live.hello(&state, &key);
        let child = |id: &str| {
            facts
                .runs
                .as_ref()
                .and_then(|runs| runs.child_result(lease, id))
        };
        for frame in frames::unacknowledged(&state, &key, &child) {
            live.send(&key, level, frame);
        }
    }
    let (more, dropped) = apply(
        lease,
        live,
        &facts.runs,
        &mut state,
        (&key, level, false),
        &request.frames,
    )?;
    changed |= more;
    if dropped {
        unpair(lease, live, sessions.as_ref(), &state, Some(&key))?;
        return Ok(Step::Left);
    }
    if changed || request.fresh {
        changed |= frames::prune(&mut state, now);
        super::bot_link_file::sweep(lease.directory(), now);
    }
    if changed {
        store(lease, Some(&state))?;
    }
    Ok(Step::Linked(key))
}

/// Takes in what a place sent: each frame once. What it hands over is started here, and what it stops is stopped.
/// Returns whether the record changed, and whether the place said goodbye.
pub(super) fn apply(
    lease: &WorkspaceLease,
    live: &Live,
    runs: &Option<Arc<super::bot_link_run::Runs>>,
    state: &mut Map<String, Value>,
    (key, level, dialed): (&str, u8, bool),
    news: &[Value],
) -> io::Result<(bool, bool)> {
    let now = crate::workspace::now_ms()?;
    let (mut changed, mut dropped) = (false, false);
    let mut accept = Vec::new();
    let mut cancel = Vec::new();
    for raw in news {
        let Some(frame) = frames::frame(raw) else {
            continue;
        };
        let child = |id: &str| runs.as_ref().and_then(|runs| runs.child_result(lease, id));
        let taken = frames::take(
            state,
            key,
            frame,
            now,
            runs.as_ref().map(|_| &child as frames::Child<'_>),
        );
        changed |= taken.changed;
        for id in &taken.unspool {
            super::bot_link_file::remove_folder(lease.directory(), key, id);
        }
        for frame in taken.send {
            live.send(key, level, frame);
        }
        accept.extend(taken.accept);
        cancel.extend(taken.cancel);
        if taken.dropped {
            dropped = true;
            break;
        }
    }
    if let Some(runs) = runs.as_ref().filter(|_| !dropped) {
        runs.accept(key, dialed, accept);
        if !cancel.is_empty() {
            runs.stop(key, Some(cancel));
        }
    }
    Ok((changed, dropped))
}

fn answer(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(LEVEL_HEADER, HeaderValue::from(u16::from(PROTOCOL_LEVEL)));
    response
}

pub(super) async fn exchange(
    reads: &Reads,
    session: String,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let request = match json_body(body, BODY_MAX).await {
        Ok(value) => match bot_link::sync(&value) {
            Some(request) => request,
            None => return error(StatusCode::BAD_REQUEST, "send { ack, frames, wait }"),
        },
        Err(refusal) => return *refusal,
    };
    let level = level_of(&headers);
    let (asked, own) = (reads.clone(), session.clone());
    let step = with_lease(reads, move |lease, facts| {
        let request_ref = &request;
        let step = receive(lease, &asked, facts, &own, level, request_ref)?;
        Ok((step, request.ack, request.wait))
    })
    .await;
    let (step, ack, wait) = match step {
        Ok(done) => done,
        Err(refusal) => return *refusal,
    };
    let key = match step {
        Step::Over(response) => return answer(response),
        Step::Left => {
            return answer(
                Json(json!({"session": reads.link.session, "frames": []})).into_response(),
            );
        }
        Step::Linked(key) => key,
    };
    if wait > 0 && !reads.link.has_outgoing(&key, ack) {
        reads.link.hold(&key, ack, wait).await;
    }
    let (asked, own, mine) = (reads.clone(), session, key.clone());
    let checked = with_lease(reads, move |lease, facts| {
        if let Some(refused) = ends_when_shared(&asked, lease, &facts)? {
            return Ok(Some(refused));
        }
        let still = matches!(&facts.state, Read::Link(state)
            if bot_link::peer_of_session(state, &own).as_deref() == Some(mine.as_str()));
        Ok((!still).then(|| forbidden(LINK_OFF)))
    })
    .await;
    match checked {
        Ok(None) => {}
        Ok(Some(refused)) => return answer(refused),
        Err(refusal) => return *refusal,
    }
    if let Some(peer) = reads.link.peers().get_mut(&key) {
        peer.online_until = Some(Instant::now() + SEEN);
    }
    let frames = reads.link.outgoing(&key, ack);
    answer(Json(json!({"session": reads.link.session, "frames": frames})).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_waits_belongs_to_one_workspace_and_is_bounded() {
        let (mine, other) = (Live::default(), Live::default());
        for n in 0..OUTBOX_MAX + 5 {
            mine.send("key", 3, json!({"t": "done", "id": n.to_string()}));
        }
        assert_eq!(mine.peers()["key"].outbox.len(), OUTBOX_MAX);
        assert!(other.peers().is_empty());
        assert_ne!(mine.session, other.session);
        mine.forget(Some("key"));
        assert!(mine.outgoing("key", 0).is_empty());
    }
}
