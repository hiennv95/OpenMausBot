//! Random send / stream / Stop / crash sequences against the durable turn and queue writers.

#[path = "../../test_model.rs"]
mod test_model;

use super::*;
use crate::desktop::FixturePeer;
use crate::workspace::turn_target::TurnTarget;
use rusqlite::OptionalExtension;
use std::collections::HashMap;
use test_model::Rng;

const BOT: &str = "bot";
const THREAD: &str = "thread";
const STOP_KIND: &str = "rust.claude.stop.pending";

#[derive(Clone, Copy, Debug)]
enum Op {
    Send(usize),
    Reply,
    Card,
    /// The chip an automatic permission verdict writes.
    Activity,
    Complete,
    Fail,
    FailStart,
    Stop,
    /// The runner's exit is persisted but settlement fails, so the dispatcher lets the turn go.
    RunnerExit,
    /// Exit confirmation and settlement, which the dispatcher runs under one lease hold.
    SettleStop,
    /// Settle the latest finished turn a second time.
    SettleAgain,
    Crash,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum StopState {
    None,
    Intent,
    Exited,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum End {
    Open,
    Answered,
    Stopped,
    Failed,
    FailedToStart,
}

struct Turn {
    id: String,
    user: Value,
    stop: StopState,
    end: End,
    committed: usize,
    replied: bool,
}

struct World {
    lease: WorkspaceLease,
    _root: tempfile::TempDir,
    writer: MessageWriter,
    target: TurnTarget,
    turns: Vec<Turn>,
    /// The turn a live dispatcher holds in memory; a crash forgets it.
    live: Option<usize>,
    /// Every row ever seen, so a row can never vanish or change its parent.
    rows: HashMap<String, Value>,
}

fn answered() -> LiveOutcome {
    LiveOutcome::Answered(Completion {
        context_tokens: None,
        usage: None,
        cost: None,
        context_window: None,
        previewed: false,
    })
}

fn writer(lease: &WorkspaceLease) -> MessageWriter {
    MessageWriter {
        file: lease.directory().join("messages.db"),
        db: Mutex::new(None),
    }
}

impl World {
    fn new() -> io::Result<Self> {
        let root = tempfile::tempdir()?;
        let lease = WorkspaceLease::acquire(root.path())?;
        let writer = writer(&lease);
        Ok(Self {
            lease,
            _root: root,
            writer,
            target: TurnTarget {
                bot_id: BOT.into(),
                thread: THREAD.into(),
            },
            turns: Vec::new(),
            live: None,
            rows: HashMap::new(),
        })
    }

    /// The turn a persisted Stop intent belongs to, per the model.
    fn pending_stop(&self) -> Option<usize> {
        self.turns
            .iter()
            .position(|turn| turn.end == End::Open && turn.stop != StopState::None)
    }

    fn apply(&mut self, op: Op) -> Result<(), String> {
        let told = |cause: io::Error| cause.to_string();
        match op {
            Op::Send(key) => {
                let send_id = format!("send-id-{key}");
                let text: TurnText = format!("request {key}").as_str().into();
                let known = self
                    .turns
                    .iter()
                    .position(|turn| turn.user["sendId"] == send_id.as_str());
                if self.live.is_some() && known.is_none() {
                    return Ok(());
                }
                let start = self
                    .writer
                    .start_bot_turn(&self.lease, BOT, THREAD, &text, Some(&send_id))
                    .map_err(told)?;
                match (start, known) {
                    (TurnStart::Existing(StoredReceipt::Accepted(row)), Some(at))
                        if row["id"] == self.turns[at].user["id"] => {}
                    (TurnStart::UnsettledStop, None) if self.pending_stop().is_some() => {}
                    (TurnStart::Started(user, _), None) if self.pending_stop().is_none() => {
                        self.live = Some(self.turns.len());
                        self.turns.push(Turn {
                            id: format!("turn-{}", self.turns.len()),
                            user,
                            stop: StopState::None,
                            end: End::Open,
                            committed: 0,
                            replied: false,
                        });
                    }
                    _ => return Err("a send or retry answered against the model".into()),
                }
            }
            Op::Reply | Op::Card | Op::Activity => {
                let Some(at) = self.live else { return Ok(()) };
                let turn = &self.turns[at];
                let user = turn.user["id"].as_str().expect("request ID");
                let saved = if matches!(op, Op::Reply) {
                    let item = format!("item-{}", turn.committed);
                    self.writer.commit_bot_reply(
                        &self.lease,
                        &self.target,
                        &turn.id,
                        user,
                        "a reply",
                        &item,
                    )
                } else {
                    let body = if matches!(op, Op::Card) {
                        json!({ "kind": "options", "card": { "requestType": "permission", "title": "Bash" } })
                    } else {
                        verdict_chip()
                    };
                    self.writer
                        .append_turn_row(&self.lease, &self.target, &turn.id, user, body)
                };
                if saved.is_ok() != (turn.stop == StopState::None) {
                    return Err(format!("output after Stop={:?}: {saved:?}", turn.stop));
                }
                if saved.is_ok() {
                    self.turns[at].committed += 1;
                    self.turns[at].replied |= matches!(op, Op::Reply);
                }
            }
            Op::Complete | Op::Fail | Op::FailStart => {
                let Some(at) = self.live else { return Ok(()) };
                let turn = &self.turns[at];
                if turn.stop != StopState::None
                    || (matches!(op, Op::FailStart) && turn.committed > 0)
                {
                    return Ok(());
                }
                let user = turn.user["id"].as_str().expect("request ID");
                match op {
                    Op::Complete => {
                        self.writer
                            .finish_bot_turn(&self.lease, &self.target, &turn.id, user, &answered())
                            .map_err(told)?;
                    }
                    Op::Fail => {
                        self.writer
                            .fail_running_bot_turn(
                                &self.lease,
                                &self.target,
                                &turn.id,
                                user,
                                "Claude turn failed.",
                                None,
                                &Value::Null,
                            )
                            .map_err(told)?;
                    }
                    _ => {
                        self.writer
                            .fail_bot_turn_start(
                                &self.lease,
                                &self.target,
                                user,
                                "Could not start Claude.",
                                false,
                            )
                            .map_err(told)?;
                    }
                }
                self.turns[at].end = match op {
                    Op::Complete => End::Answered,
                    Op::Fail => End::Failed,
                    _ => End::FailedToStart,
                };
                self.live = None;
            }
            Op::Stop => {
                if let Some(at) = self.live {
                    let turn = &self.turns[at];
                    let user = turn.user["id"].as_str().expect("request ID");
                    let first = turn.stop == StopState::None;
                    let row = self
                        .writer
                        .cancel_bot_turn(&self.lease, &self.target, &turn.id, user)
                        .map_err(told)?;
                    if row.is_some() != first {
                        return Err("Stop must record the intent exactly once".into());
                    }
                    if first {
                        self.turns[at].stop = StopState::Intent;
                    }
                    return Ok(());
                }
                let pending = self.pending_stop();
                let recovered = self
                    .writer
                    .recover_bot_stop(&self.lease, &self.target, None);
                match (pending.map(|at| (at, self.turns[at].stop)), recovered) {
                    (None, Ok(None)) => {}
                    (Some((_, StopState::Intent)), Err(_)) => {}
                    (Some((at, StopState::Exited)), Ok(Some((turn, _))))
                        if turn == self.turns[at].id =>
                    {
                        self.turns[at].end = End::Stopped;
                    }
                    (pending, recovered) => {
                        return Err(format!(
                            "Stop recovery of {pending:?} answered {:?}",
                            recovered.map(|saved| saved.map(|(turn, _)| turn))
                        ));
                    }
                }
            }
            Op::RunnerExit | Op::SettleStop => {
                let Some(at) = self.live else { return Ok(()) };
                let turn = &self.turns[at];
                if turn.stop != StopState::Intent {
                    return Ok(());
                }
                let user = turn.user["id"].as_str().expect("request ID");
                self.writer
                    .confirm_stop_runner_exit(&self.lease, &self.target, &turn.id, user)
                    .map_err(told)?;
                if matches!(op, Op::SettleStop) {
                    self.writer
                        .finish_bot_turn(
                            &self.lease,
                            &self.target,
                            &turn.id,
                            user,
                            &LiveOutcome::Stopped,
                        )
                        .map_err(told)?;
                    self.turns[at].end = End::Stopped;
                }
                self.turns[at].stop = StopState::Exited;
                self.live = None;
            }
            Op::SettleAgain => {
                let Some(turn) = self
                    .turns
                    .iter()
                    .rev()
                    .find(|turn| matches!(turn.end, End::Answered | End::Stopped))
                else {
                    return Ok(());
                };
                let user = turn.user["id"].as_str().expect("request ID");
                for outcome in [answered(), LiveOutcome::Stopped] {
                    if self
                        .writer
                        .finish_bot_turn(&self.lease, &self.target, &turn.id, user, &outcome)
                        .is_ok()
                    {
                        return Err(format!("{} settled twice", turn.id));
                    }
                }
            }
            Op::Crash => {
                self.writer = writer(&self.lease);
                self.live = None;
                History::open(&self.lease)
                    .map_err(told)?
                    .recover_interrupted_work(&self.lease, |_, _| QueueRecovery::LocalTurn)
                    .map_err(told)?;
            }
        }
        Ok(())
    }

    fn check(&mut self) -> Result<(), String> {
        let file = self.lease.directory().join("messages.db");
        if !file.exists() {
            return Ok(());
        }
        let db = Connection::open(file).map_err(|cause| cause.to_string())?;
        let rows = rows(&db)?;
        branch_is_whole(&db, &rows, &mut self.rows)?;
        let intents: i64 = db
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name = 'command_receipts'",
                [],
                |row| row.get(0),
            )
            .map_err(|cause| cause.to_string())?;
        let intents: i64 = if intents == 0 {
            0
        } else {
            db.query_row(
                "SELECT count(*) FROM command_receipts WHERE kind = ?1",
                [STOP_KIND],
                |row| row.get(0),
            )
            .map_err(|cause| cause.to_string())?
        };
        if intents != i64::from(self.pending_stop().is_some()) {
            return Err(format!(
                "{intents} persisted Stop intents, expected one exactly while a Stop is unsettled"
            ));
        }
        for turn in &self.turns {
            let user = rows
                .iter()
                .find(|row| row["id"] == turn.user["id"])
                .ok_or_else(|| format!("{}: the person's message is gone", turn.id))?;
            if user["text"] != turn.user["text"] {
                return Err(format!("{}: the person's message changed", turn.id));
            }
            if user["requestCancelled"] == true
                && turn.stop == StopState::None
                && turn.end == End::Open
            {
                return Err(format!("{}: cancelled without a Stop", turn.id));
            }
            if turn.stop != StopState::None && user["requestCancelled"] != true {
                return Err(format!("{}: a Stop was forgotten", turn.id));
            }
            let of_turn = |kind: &str| -> Vec<&Value> {
                rows.iter()
                    .filter(|row| row["turnId"] == turn.id.as_str() && row["kind"] == kind)
                    .collect()
            };
            let terminals = of_turn("text")
                .iter()
                .filter(|row| row["turnTerminal"] == true)
                .count();
            let stopped = of_turn("activity")
                .iter()
                .filter(|row| row["tool"]["name"] == "stopped: You stopped this.")
                .count();
            let digests = of_turn("digest").len();
            if turn.end != End::Open && terminals != usize::from(turn.replied) {
                return Err(format!("{}: {terminals} terminal replies", turn.id));
            }
            if turn.end == End::Open && terminals > 0 {
                return Err(format!("{}: terminal before settlement", turn.id));
            }
            let expected = match turn.end {
                End::Open => (0, 0),
                End::Answered => (1, 0),
                End::Stopped => (1, 1),
                // The error row carries no turn ID, so only the digest counts for this turn.
                End::Failed => (1, 0),
                End::FailedToStart => (0, 0),
            };
            if (digests, stopped) != expected {
                return Err(format!(
                    "{} {:?}: {digests} digests and {stopped} stop rows",
                    turn.id, turn.end
                ));
            }
            if turn.end == End::Answered && user["requestPending"] != false {
                return Err(format!("{}: answered but still pending", turn.id));
            }
        }
        Ok(())
    }
}

fn rows(db: &Connection) -> Result<Vec<Value>, String> {
    let mut statement = db
        .prepare("SELECT json FROM messages ORDER BY rowid")
        .map_err(|cause| cause.to_string())?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|cause| cause.to_string())?;
    rows.map(|raw| {
        serde_json::from_str(&raw.map_err(|cause| cause.to_string())?)
            .map_err(|cause| cause.to_string())
    })
    .collect()
}

/// Without edits a thread is one chain: one leaf, and every row is its ancestor.
fn branch_is_whole(
    db: &Connection,
    rows: &[Value],
    seen: &mut HashMap<String, Value>,
) -> Result<(), String> {
    for (id, parent) in seen.iter() {
        match rows.iter().find(|row| row["id"] == id.as_str()) {
            Some(row) if row["parentId"] == *parent => {}
            _ => return Err(format!("row {id} vanished or moved")),
        }
    }
    for row in rows {
        seen.insert(
            row["id"].as_str().expect("row ID").to_owned(),
            row["parentId"].clone(),
        );
    }
    if rows.is_empty() {
        return Ok(());
    }
    let mut at = active_leaf(db, THREAD)
        .map_err(|cause| cause.to_string())?
        .ok_or("no active leaf")?;
    let mut on_branch = 0;
    loop {
        let row = rows
            .iter()
            .find(|row| row["id"] == at.as_str())
            .ok_or_else(|| format!("branch reaches missing row {at}"))?;
        on_branch += 1;
        match row["parentId"].as_str() {
            Some(parent) if on_branch <= rows.len() => at = parent.to_owned(),
            _ => break,
        }
    }
    if on_branch != rows.len() {
        let kinds: Vec<_> = rows.iter().map(|row| row["kind"].clone()).collect();
        return Err(format!(
            "only {on_branch} of {} rows are on the active branch: {kinds:?}",
            rows.len()
        ));
    }
    Ok(())
}

fn verdict_chip() -> Value {
    json!({ "kind": "activity", "tool": { "name": "approved Read (its own files)", "ok": true } })
}

fn turn_op(rng: &mut Rng) -> Op {
    match rng.below(22) {
        0..=3 => Op::Send(rng.below(4)),
        4..=5 => Op::Reply,
        6 => Op::Card,
        7..=8 => Op::Complete,
        9 => Op::Fail,
        10 => Op::FailStart,
        11..=13 => Op::Stop,
        14..=15 => Op::RunnerExit,
        16 => Op::SettleStop,
        17 => Op::SettleAgain,
        18..=19 => Op::Activity,
        _ => Op::Crash,
    }
}

fn run_turns(ops: &[Op]) -> Result<(), String> {
    let mut world = World::new().map_err(|cause| cause.to_string())?;
    for (step, &op) in ops.iter().enumerate() {
        world
            .apply(op)
            .and_then(|()| world.check())
            .map_err(|cause| format!("step {step} {op:?}: {cause}"))?;
    }
    Ok(())
}

#[test]
fn random_turn_sequences_keep_every_message_and_settle_once() {
    test_model::check(test_model::sequences(150), 24, turn_op, run_turns);
}

/// Shrunk counterexamples, pinned because the random run does not reliably reach them.
#[test]
fn a_permission_card_as_the_newest_row_keeps_the_turn_whole() {
    use Op::*;
    for ops in [
        &[Send(0), Card, Fail][..],
        &[Send(0), Card, Stop, RunnerExit, Crash, Send(1)],
        &[Send(0), Reply, Card, Fail],
        &[Send(0), Reply, Card, SettleStop, Stop, SettleStop],
    ] {
        assert_eq!(run_turns(ops), Ok(()), "{ops:?}");
    }
}

/// Rows written after the reply must not take its terminal mark or a saved Stop with them.
#[test]
fn a_verdict_chip_as_the_newest_row_keeps_the_turn_whole() {
    use Op::*;
    for ops in [
        &[Send(0), Reply, Activity, Complete][..],
        &[Send(0), Reply, Activity, Fail],
        &[Send(0), Reply, Card, Activity, SettleStop],
        &[Send(0), Activity, Stop, RunnerExit, Crash, Send(1)],
        &[Send(0), Reply, Activity, Stop, RunnerExit, Stop],
    ] {
        assert_eq!(run_turns(ops), Ok(()), "{ops:?}");
    }
}

#[derive(Clone, Copy, Debug)]
enum QueueOp {
    Enqueue(usize),
    DirectSteer(usize),
    ClaimSteer(usize),
    FinishSteer(bool),
    Cancel(usize),
    Send,
    Drain { refused: bool },
    Reply,
    Activity,
    Settle,
    Crash,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Fate {
    Pending,
    /// Claimed for steering, with no conversation row yet.
    Claimed,
    /// In the transcript, its claim held until the turn settles.
    Started,
    Delivered,
    Cancelled,
}

struct QueueWorld {
    turns: World,
    keys: HashMap<usize, (String, Fate)>,
    batch: Option<SteeringBatch>,
    /// The running turn's request and the queue claims it settles.
    running: Option<(String, Value, Vec<String>)>,
    started: usize,
    /// The running turn has a committed reply.
    replied: bool,
    /// The running turn has accepted a steer.
    steered: bool,
}

impl QueueWorld {
    fn new() -> io::Result<Self> {
        let turns = World::new()?;
        MessageWriter::initialize(&turns.lease.directory().join("messages.db"), &turns.lease)?;
        Ok(Self {
            turns,
            keys: HashMap::new(),
            batch: None,
            running: None,
            started: 0,
            replied: false,
            steered: false,
        })
    }

    fn id(&self, key: usize) -> Option<&str> {
        self.keys.get(&key).map(|(id, _)| id.as_str())
    }

    fn set(&mut self, ids: &[String], from: Fate, to: Fate) {
        for (id, fate) in self.keys.values_mut() {
            if *fate == from && ids.contains(id) {
                *fate = to;
            }
        }
    }

    fn batch_ids(batch: &SteeringBatch) -> Vec<String> {
        batch
            .chips()
            .map(|chip| chip["queueId"].as_str().expect("queue ID").to_owned())
            .collect()
    }

    fn answers(&self, key: usize, receipt: &SendReceipt) -> Result<(), String> {
        let fate = self.keys.get(&key).map(|(_, fate)| *fate);
        let matches = match (fate, receipt) {
            (None, SendReceipt::New) => true,
            (Some(Fate::Pending), SendReceipt::Queued(item)) => {
                Some(item.id.as_str()) == self.id(key)
            }
            (Some(Fate::Claimed), SendReceipt::Unavailable) => true,
            (Some(Fate::Started | Fate::Delivered), SendReceipt::Accepted(row)) => {
                row["sendId"] == format!("queue-id-{key}") && row["text"] == format!("queued {key}")
            }
            (Some(Fate::Cancelled), SendReceipt::Cancelled) => true,
            _ => false,
        };
        if matches {
            Ok(())
        } else {
            Err(format!("key {key} is {fate:?} but its receipt disagrees"))
        }
    }

    fn apply(&mut self, op: QueueOp) -> Result<(), String> {
        let told = |cause: io::Error| cause.to_string();
        match op {
            QueueOp::Enqueue(key) => {
                let (receipt, created) = History::enqueue(
                    &self.turns.lease,
                    BOT,
                    THREAD,
                    Some(&format!("queue-id-{key}")),
                    &format!("queued {key}").as_str().into(),
                    FixturePeer::Local,
                )
                .map_err(told)?;
                if created == self.keys.contains_key(&key) {
                    return Err(format!("key {key} was accepted twice or dropped"));
                }
                if let (true, SendReceipt::Queued(item)) = (created, &receipt) {
                    self.keys.insert(key, (item.id.clone(), Fate::Pending));
                }
                self.answers(key, &receipt)?;
            }
            QueueOp::DirectSteer(key) => {
                if self.running.is_none() || self.batch.is_some() {
                    return Ok(());
                }
                let claim = History::claim_direct_steering(
                    &self.turns.lease,
                    BOT,
                    THREAD,
                    Some(&format!("queue-id-{key}")),
                    &format!("queued {key}").as_str().into(),
                    FixturePeer::Local,
                )
                .map_err(told)?;
                match claim {
                    Ok(batch) if !self.keys.contains_key(&key) => {
                        self.keys
                            .insert(key, (Self::batch_ids(&batch)[0].clone(), Fate::Claimed));
                        self.batch = Some(batch);
                    }
                    Ok(_) => return Err(format!("key {key} was claimed twice")),
                    Err(receipt) => {
                        if !self.keys.contains_key(&key) {
                            return Err(format!("new key {key} was refused"));
                        }
                        self.answers(key, &receipt)?;
                    }
                }
            }
            QueueOp::ClaimSteer(key) => {
                if self.running.is_none() || self.batch.is_some() {
                    return Ok(());
                }
                let Some(id) = self.id(key).map(str::to_owned) else {
                    return Ok(());
                };
                let pending = self.keys[&key].1 == Fate::Pending;
                match History::claim_steering(
                    &self.turns.lease,
                    BOT,
                    THREAD,
                    &id,
                    FixturePeer::Local,
                )
                .map_err(told)?
                {
                    SteerClaim::Claimed(batch) if pending => {
                        self.set(&Self::batch_ids(&batch), Fate::Pending, Fate::Claimed);
                        self.batch = Some(batch);
                    }
                    SteerClaim::Missing if !pending => {}
                    _ => return Err(format!("steering claim of {key} ignored its state")),
                }
            }
            QueueOp::FinishSteer(sent) => {
                let Some(batch) = self.batch.take() else {
                    return Ok(());
                };
                History::finish_steering(&self.turns.lease, THREAD, &batch, sent).map_err(told)?;
                self.steered |= sent;
                let to = if sent { Fate::Delivered } else { Fate::Pending };
                self.set(&Self::batch_ids(&batch), Fate::Claimed, to);
            }
            QueueOp::Cancel(key) => {
                let Some(id) = self.id(key).map(str::to_owned) else {
                    return Ok(());
                };
                let pending = self.keys[&key].1 == Fate::Pending;
                let removed = matches!(
                    History::cancel_followup(
                        &self.turns.lease,
                        BOT,
                        THREAD,
                        &id,
                        FixturePeer::Local
                    )
                    .map_err(told)?,
                    QueueCancellation::Removed
                );
                if removed != pending {
                    return Err(format!("cancel of {key} ignored its state"));
                }
                if removed {
                    self.set(&[id], Fate::Pending, Fate::Cancelled);
                }
            }
            QueueOp::Send => {
                if self.running.is_some() {
                    return Ok(());
                }
                let (user, _) =
                    History::start_turn(&self.turns.lease, THREAD, &"direct".into(), None)
                        .map_err(told)?;
                self.started += 1;
                self.replied = false;
                self.steered = false;
                self.running = Some((format!("turn-{}", self.started), user, Vec::new()));
            }
            QueueOp::Drain { refused } => {
                if self.running.is_some() {
                    return Ok(());
                }
                let waiting: Vec<String> = self
                    .keys
                    .values()
                    .filter(|(_, fate)| *fate == Fate::Pending)
                    .map(|(id, _)| id.clone())
                    .collect();
                let start = History::start_queued_turn(
                    &self.turns.lease,
                    BOT,
                    THREAD,
                    refused.then_some("paused"),
                )
                .map_err(told)?;
                if start.is_some() == waiting.is_empty() {
                    return Err("the drain disagrees about what is waiting".into());
                }
                let Some(start) = start else { return Ok(()) };
                if refused {
                    self.set(&waiting, Fate::Pending, Fate::Delivered);
                } else {
                    self.set(&waiting, Fate::Pending, Fate::Started);
                    self.started += 1;
                    let user = start.rows.last().expect("drained request").clone();
                    self.replied = false;
                    self.steered = false;
                    self.running = Some((format!("turn-{}", self.started), user, waiting));
                }
            }
            QueueOp::Reply => {
                let Some((turn, user, _)) = &self.running else {
                    return Ok(());
                };
                History::append_live_answer(
                    &self.turns.lease,
                    THREAD,
                    turn,
                    user["id"].as_str().expect("request ID"),
                    "a reply",
                )
                .map_err(told)?;
                self.replied = true;
            }
            QueueOp::Activity => {
                // Only the Claude dispatch writes these rows, and it never steers.
                let Some((turn, user, _)) = self.running.as_ref().filter(|_| !self.steered) else {
                    return Ok(());
                };
                let target = TurnTarget {
                    bot_id: BOT.into(),
                    thread: THREAD.into(),
                };
                writer(&self.turns.lease)
                    .append_turn_row(
                        &self.turns.lease,
                        &target,
                        turn,
                        user["id"].as_str().expect("request ID"),
                        verdict_chip(),
                    )
                    .map_err(told)?;
            }
            QueueOp::Settle => {
                if self.batch.is_some() {
                    return Ok(());
                }
                let Some((turn, user, ids)) = self.running.take() else {
                    return Ok(());
                };
                History::settle_turn(
                    &self.turns.lease,
                    THREAD,
                    BOT,
                    &turn,
                    user,
                    &answered(),
                    &ids,
                )
                .map_err(told)?;
                let db = Connection::open(self.turns.lease.directory().join("messages.db"))
                    .map_err(|cause| cause.to_string())?;
                let terminals = rows(&db)?
                    .iter()
                    .filter(|row| row["turnId"] == turn.as_str() && row["turnTerminal"] == true)
                    .count();
                if terminals != usize::from(self.replied) {
                    return Err(format!(
                        "{turn}: {terminals} terminal replies after settling"
                    ));
                }
                self.set(&ids, Fate::Started, Fate::Delivered);
            }
            QueueOp::Crash => {
                self.batch = None;
                self.running = None;
                self.turns.apply(Op::Crash)?;
                for (_, fate) in self.keys.values_mut() {
                    if matches!(fate, Fate::Claimed | Fate::Started) {
                        *fate = Fate::Delivered;
                    }
                }
            }
        }
        Ok(())
    }

    fn check(&mut self) -> Result<(), String> {
        let db = Connection::open(self.turns.lease.directory().join("messages.db"))
            .map_err(|cause| cause.to_string())?;
        let rows = rows(&db)?;
        branch_is_whole(&db, &rows, &mut self.turns.rows)?;
        let history = History::open(&self.turns.lease).map_err(|cause| cause.to_string())?;
        for (&key, (id, fate)) in &self.keys {
            let send_id = format!("queue-id-{key}");
            let written = rows
                .iter()
                .filter(|row| row["sendId"] == send_id.as_str())
                .count();
            let claim: Option<String> = db
                .query_row(
                    "SELECT status FROM chat_followups WHERE id = ?1",
                    [id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|cause| cause.to_string())?;
            let expected = match fate {
                Fate::Pending => (Some("pending"), 0),
                Fate::Claimed => (Some("dispatching"), 0),
                Fate::Started => (Some("dispatching"), 1),
                Fate::Delivered => (None, 1),
                Fate::Cancelled => (Some("cancelled"), 0),
            };
            if (claim.as_deref(), written) != expected {
                return Err(format!(
                    "key {key} {fate:?}: claim {claim:?} and {written} rows"
                ));
            }
            let receipt = history
                .receipt(BOT, THREAD, &send_id)
                .map_err(|cause| cause.to_string())?;
            self.answers(key, &receipt)?;
        }
        Ok(())
    }
}

fn queue_op(rng: &mut Rng) -> QueueOp {
    match rng.below(22) {
        0..=3 => QueueOp::Enqueue(rng.below(4)),
        4 => QueueOp::DirectSteer(rng.below(4)),
        5..=6 => QueueOp::ClaimSteer(rng.below(4)),
        7..=8 => QueueOp::FinishSteer(rng.below(2) == 0),
        9 => QueueOp::Cancel(rng.below(4)),
        10..=11 => QueueOp::Send,
        12..=13 => QueueOp::Drain {
            refused: rng.below(4) == 0,
        },
        14..=15 => QueueOp::Reply,
        16..=17 => QueueOp::Settle,
        18..=19 => QueueOp::Activity,
        _ => QueueOp::Crash,
    }
}

#[test]
fn random_queue_sequences_keep_each_send_exactly_once() {
    test_model::check(test_model::sequences(150), 24, queue_op, |ops| {
        let mut world = QueueWorld::new().map_err(|cause| cause.to_string())?;
        for (step, &op) in ops.iter().enumerate() {
            world
                .apply(op)
                .and_then(|()| world.check())
                .map_err(|cause| format!("step {step} {op:?}: {cause}"))?;
        }
        Ok(())
    });
}

const SETTLEMENT: &str = include_str!("../../../../../verification/formal/smt/settlement.smt2");

#[test]
#[ignore = "needs z3"]
fn settlement_eligibility_matches_the_smt_model() -> io::Result<()> {
    let db = sql(Connection::open_in_memory())?;
    sql(db.execute_batch(include_str!("message_schema.sql")))?;
    let intent = json!({
        "botId": BOT, "turnId": "turn", "requestId": "request", "runnerExited": true,
    });
    let mut script = SETTLEMENT.to_owned();
    let mut cases = Vec::new();
    // Bits: pending, cancelled, leaf is the request, bot, own turn, own request, permission, terminal.
    for bits in 0..1u32 << 8 {
        for kind in ["text", "options", "activity", "digest"] {
            let [
                pending,
                cancelled,
                is_request,
                bot,
                turn,
                request,
                permission,
                terminal,
            ] = std::array::from_fn(|bit| bits >> bit & 1 == 1);
            sql(db.execute_batch("DELETE FROM messages; DELETE FROM thread_state"))?;
            let user = json!({
                "id": "request", "requestPending": pending, "requestCancelled": cancelled,
            });
            sql(db.execute(
                "INSERT INTO messages (thread_id, id, at, role, kind, json) VALUES (?1, 'request', 1, 'user', 'text', ?2)",
                (THREAD, user.to_string()),
            ))?;
            let leaf = if is_request { "request" } else { "leaf" };
            if !is_request {
                let row = json!({
                    "id": "leaf", "kind": kind,
                    "turnId": if turn { "turn" } else { "other" },
                    "requestMessageId": if request { "request" } else { "other" },
                    "card": { "requestType": if permission { "permission" } else { "question" } },
                    "turnTerminal": terminal,
                });
                sql(db.execute(
                    "INSERT INTO messages (thread_id, id, at, role, kind, json) VALUES (?1, 'leaf', 2, ?2, ?3, ?4)",
                    (THREAD, if bot { "bot" } else { "user" }, kind, row.to_string()),
                ))?;
            }
            set_leaf(&db, THREAD, leaf)?;
            sql(db.execute(
                "INSERT OR REPLACE INTO command_receipts VALUES (?1, ?2, 0, ?3)",
                (STOP_KIND, THREAD, intent.to_string()),
            ))?;
            let eligible = pending_turn(&db, THREAD, "turn", "request", true).is_ok();
            let recoverable = stop::has_pending(&db, BOT, THREAD)?;
            let arguments = format!(
                "{pending} {cancelled} {is_request} {bot} {turn} {request} {} {} {permission} {terminal} {}",
                kind == "text",
                kind == "options",
                kind == "activity",
            );
            script.push_str(&format!(
                "(push)(assert (not (and (= (eligible {arguments}) {eligible}) (= (recoverable {arguments}) {recoverable}))))(check-sat)(pop)\n"
            ));
            cases.push(arguments);
        }
    }
    let file = tempfile::NamedTempFile::new()?;
    std::fs::write(file.path(), script)?;
    let output = std::process::Command::new("z3").arg(file.path()).output()?;
    let answers = String::from_utf8_lossy(&output.stdout);
    assert_eq!(answers.lines().count(), cases.len(), "{answers}");
    for (case, answer) in cases.iter().zip(answers.lines()) {
        assert_eq!(answer, "unsat", "model and code disagree on {case}");
    }
    Ok(())
}

/// A later turn's steered message must not let an earlier unsettled turn settle on top of it.
#[test]
fn an_earlier_turn_cannot_settle_through_another_turns_steer() -> io::Result<()> {
    let world = World::new()?;
    MessageWriter::initialize(&world.lease.directory().join("messages.db"), &world.lease)?;
    let lease = &world.lease;
    let (first, _) = History::start_turn(lease, THREAD, &"first".into(), None)?;
    History::start_turn(lease, THREAD, &"second".into(), None)?;
    let Ok(batch) = History::claim_direct_steering(
        lease,
        BOT,
        THREAD,
        Some("steer-send-id"),
        &"steer".into(),
        FixturePeer::Local,
    )?
    else {
        panic!("a new steer is claimed");
    };
    History::finish_steering(lease, THREAD, &batch, true)?;
    let settled = History::settle_turn(lease, THREAD, BOT, "turn-1", first, &answered(), &[]);
    assert_eq!(
        settled.err().expect("not this turn's branch").to_string(),
        "lost live reply ownership"
    );
    Ok(())
}
