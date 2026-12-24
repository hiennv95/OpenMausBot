//! Where `POST /api/internal/coordinate-bots` hands a call on: the backend that owns the bots, their conversations and
//! the coordinator record implements it.

use super::capability::Capability;
use super::coordinate::Call;
use super::files::Staged;
use super::reach::{handoff_problem, resolve, supported};
use super::roster::Roster;
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;

/// The turn that calls: its bot, its conversation and its generation, read from its capability, never from the call.
#[derive(Clone, Debug)]
pub struct Calling {
    pub bot_id: String,
    pub thread_id: String,
    pub generation: String,
}

impl Calling {
    pub fn of(capability: &Capability) -> Self {
        Self {
            bot_id: capability.bot_id.clone(),
            thread_id: capability.thread_id.clone(),
            generation: capability.generation.clone(),
        }
    }
}

pub type StagedAnswer<'a> = Pin<Box<dyn Future<Output = Result<Staged, (u16, Value)>> + Send + 'a>>;

/// Where a bot's `attach_file` is copied into the store and shown in its conversation.
pub trait AttachSource: Send + Sync {
    fn attach<'a>(
        &'a self,
        calling: Calling,
        path: String,
        name: Option<String>,
        active: &'a (dyn Fn() -> bool + Send + Sync),
    ) -> Answered<'a>;
}

pub type Answered<'a> = Pin<Box<dyn Future<Output = (u16, Value)> + Send + 'a>>;

pub trait HandoffSource: Send + Sync {
    /// Before the call is admitted: stores the call's files, or answers why it cannot (pinned Node's `handoffFiles.coordinate`).
    fn stage_files(&self, calling: &Calling, call: &Call) -> StagedAnswer<'_>;
    /// After the send: what the files cost the sender's day, and the sentence that says who got them.
    fn settle_files(&self, calling: &Calling, staged: Staged, result: (u16, Value))
    -> Answered<'_>;
    /// Why the calling conversation may not hand work on at all, in words; `None` when it may.
    fn source_problem(&self, calling: &Calling) -> Option<String>;
    /// The refusal of a call that names a room, or that comes from one: its status and words.
    fn room_problem(&self, calling: &Calling, group_id: Option<&str>) -> Option<(u16, String)>;
    /// The route's status and body for a call whose teammates are resolved and may be reached.
    fn coordinate(&self, calling: Calling, call: Call, targets: Vec<String>) -> Answered<'_>;
    /// The status of one hand-off (`id`) or of every open one of the calling conversation (`id` empty), waiting up to
    /// `wait_ms` for the first to settle while `active` says the calling turn still runs.
    fn assignment_status<'a>(
        &'a self,
        calling: Calling,
        id: String,
        wait_ms: u64,
        active: &'a (dyn Fn() -> bool + Send + Sync),
    ) -> Answered<'a>;
}

pub(super) fn refusal(status: u16, error: impl Into<String>) -> (u16, Value) {
    (status, json!({ "error": error.into() }))
}

/// Pinned Node's `coordinateHere` up to the first thing it would write: the refusals a bot reads, in Node's order.
pub(super) fn admit(
    source: &dyn HandoffSource,
    roster: &Roster,
    calling: &Calling,
    call: &Call,
) -> Result<Vec<String>, (u16, Value)> {
    if let Some(problem) = source.source_problem(calling) {
        return Err(refusal(403, problem));
    }
    if call.consult && !call.resume {
        return Err(refusal(
            400,
            "consult asks a question whose answer comes back to you; leave reply out",
        ));
    }
    if let Some((status, words)) = source.room_problem(calling, call.group_id.as_deref()) {
        return Err(refusal(status, words));
    }
    supported(roster)
        .map_err(|why| refusal(409, format!("not ported to the Rust backend: {}", why.0)))?;
    let mut targets: Vec<String> = Vec::new();
    for raw in &call.bot_ids {
        let found = resolve(roster, &calling.bot_id, raw).map_err(|words| refusal(403, words))?;
        targets.push(found.id);
    }
    let distinct: std::collections::HashSet<&String> = targets.iter().collect();
    if distinct.len() != targets.len() {
        return Err(refusal(
            400,
            "bot_ids name the same teammate twice — send each teammate once",
        ));
    }
    for target in &targets {
        if let Some(problem) = handoff_problem(roster, &calling.bot_id, target, false) {
            return Err(refusal(403, problem));
        }
    }
    Ok(targets)
}
