use super::schema::Rec;
use super::store::{Event, Filter, InboxRow, Owner, Store};
use super::{STOPPED_BY_USER, STOPPED_WITH_REQUEST};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io;

const BRIEF_MAX: usize = 12_000;
const RESULT_MAX: usize = 12_000;
const DETAIL_MAX: usize = 400;

const NOT_RUNNING: &str = "The originating room task is no longer running";
const NO_TURN: &str = "The requesting turn has no root (no turn)";
const WRONG_SPEAKER: &str = "The handoff belongs to a different room speaker";
const ANCESTOR: &str = "Cannot assign work back to an ancestor; results return automatically";
const STOPPED_AGAIN: &str = "The person stopped this teammate's work on this request. It isn't handed out again until the person asks again: tell them what you still wanted done, and don't send it another way.";
const DEPTH: &str = "Room handoff depth limit reached";
const STOPPED_BEFORE_START: &str = "Stopped before it started";
const STOPPED_BEFORE_RESUME: &str = "Stopped before it resumed";
/// How long a person's stop holds against the same request coming back.
const STOP_MEMORY_MS: u64 = 24 * 60 * 60_000;
const ALREADY_COMPLETED: &str = "This agent already completed your assignment. Do not send acknowledgements or approvals as new work. Finish with your decision; results return automatically. Only use rework=true for concrete additional work.";

/// The runtime's caps as the coordinator sets them (`RuntimeCoordinator`'s constructor and `handoffLimits`).
pub struct Limits {
    pub depth: u64,
    pub requests: u64,
    pub executions: u64,
    pub wakes: u64,
    pub total_executions: u64,
    pub failed_in_a_row: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            depth: 4,
            requests: 64,
            executions: 96,
            wakes: 48,
            total_executions: 300,
            failed_in_a_row: 5,
        }
    }
}

#[derive(Clone)]
pub struct Address {
    pub bot_id: String,
    pub thread_id: String,
    pub group_id: Option<String>,
}

/// What opened a root: who asked and where the work came from.
pub struct Opener {
    pub origin: Value,
    pub requester: Value,
}

pub struct BeginTurn {
    pub id: String,
    pub address: Address,
    pub brief: String,
    pub level: String,
    pub opener: Opener,
    pub goal_run_id: Option<String>,
}

pub struct Enqueue {
    pub source: Address,
    pub generation: String,
    pub target: Address,
    pub text: String,
    pub mode: String,
    pub reply: Option<String>,
    pub standing: bool,
    pub done_when: Option<String>,
    pub own_level: String,
    pub rework: bool,
    /// One id for every hand-off of a call that names several teammates: they count as one request.
    pub fan_out: Option<String>,
    /// The target is a new thread of the requester's own bot (`start_thread` with report back).
    pub own_thread: bool,
}

pub struct EnqueueError(pub String);

pub struct Handoff {
    pub node: Rec,
    pub duplicate: bool,
}

/// What a turn of the fake or real engine ended with.
pub struct TurnEnd {
    pub ok: bool,
    pub text: String,
    pub stalled: bool,
    pub evidence: Option<Value>,
}

pub struct Turn {
    pub id: String,
    /// A due asker's turn: what it waits on came back.
    pub resumed: bool,
    /// Every settled hand-off of that asker, as its turn reads them, oldest first.
    pub settled: Vec<Rec>,
}

type Validate = Box<dyn Fn(&Rec, Option<&Rec>) -> Option<String> + Send>;

/// What `assignment_status` answers from: the row, what it handed out, and what woke its requester.
pub struct Status {
    pub assignment: Rec,
    pub children: Vec<Rec>,
    pub inbox: Vec<InboxRow>,
}

/// The person's stop of a request, remembered in memory for a day.
struct Stop {
    at: u64,
    request: String,
    bots: HashSet<String>,
    root_id: Option<String>,
}

type Limiter = Box<dyn Fn(&str, &dyn Fn() -> usize, &str) -> Option<String> + Send>;
type Chiefs = Box<dyn Fn(&str) -> bool + Send>;
type Slots = Box<dyn Fn(&str, &HashSet<String>) -> Option<String> + Send>;
type Naming = Box<dyn Fn(&Rec, Option<&Rec>) -> String + Send>;

pub struct Runtime {
    store: Store,
    limits: Limits,
    now: Box<dyn Fn() -> u64 + Send>,
    validate: Validate,
    engaged: Box<dyn Fn(&str) -> bool + Send>,
    /// A host that reports busy threads gives its own words for a turn held behind one.
    hosted: bool,
    slots: Slots,
    chiefs: Chiefs,
    limiter: Limiter,
    naming: Naming,
    stops: RefCell<Vec<Stop>>,
    held_for: RefCell<HashMap<String, String>>,
    /// The settled hand-offs each running turn was woken with: they are not news when it ends.
    carried: RefCell<HashMap<String, HashSet<String>>>,
}

fn text<'a>(row: &'a Rec, key: &str) -> &'a str {
    row.get(key).and_then(Value::as_str).unwrap_or("")
}

fn at(row: &Rec, path: &[&str]) -> Option<Value> {
    let mut found = row.get(*path.first()?)?;
    for key in &path[1..] {
        found = found.get(*key)?;
    }
    Some(found.clone())
}

fn is_terminal(row: &Rec) -> bool {
    matches!(text(row, "status"), "completed" | "failed" | "cancelled")
}

/// JavaScript's `slice(0, max)`, which counts UTF-16 units.
fn clip(value: &str, max: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for character in value.chars() {
        units += character.len_utf16();
        if units > max {
            break;
        }
        out.push(character);
    }
    out
}

fn awaited(rows: Vec<Rec>) -> Vec<Rec> {
    rows.into_iter()
        .filter(|row| text(row, "reply") != "none")
        .collect()
}

fn unattended(root: &Rec) -> bool {
    at(root, &["origin", "kind"]).is_some_and(|kind| kind != "person")
}

fn budgets(row: &mut Rec) -> Option<&mut serde_json::Map<String, Value>> {
    row.get_mut("budgets").and_then(Value::as_object_mut)
}

fn bump(map: &mut serde_json::Map<String, Value>, key: &str, by: u64) -> u64 {
    let next = map.get(key).and_then(Value::as_u64).unwrap_or(0) + by;
    map.insert(key.into(), json!(next));
    next
}

impl Runtime {
    pub fn new(store: Store, limits: Limits, now: impl Fn() -> u64 + Send + 'static) -> Self {
        Self {
            store,
            limits,
            now: Box::new(now),
            validate: Box::new(|_, _| None),
            engaged: Box::new(|_| false),
            hosted: false,
            slots: Box::new(|_, _| None),
            chiefs: Box::new(|_| false),
            limiter: Box::new(|_, _, _| None),
            naming: Box::new(|_, parent| {
                parent.map_or("person".to_owned(), |parent| {
                    text_at(parent, &["assignee", "botId"])
                })
            }),
            stops: RefCell::new(Vec::new()),
            held_for: RefCell::new(HashMap::new()),
            carried: RefCell::new(HashMap::new()),
        }
    }

    /// What the host refuses to let a node run or answer (Node's `host.validate`).
    pub fn validating(
        mut self,
        validate: impl Fn(&Rec, Option<&Rec>) -> Option<String> + Send + 'static,
    ) -> Self {
        self.validate = Box::new(validate);
        self
    }

    /// Conversations that something outside the record is working in, so queued work for them waits.
    pub fn engaging(mut self, engaged: impl Fn(&str) -> bool + Send + 'static) -> Self {
        self.engaged = Box::new(engaged);
        self.hosted = true;
        self
    }

    /// Why a bot cannot take another turn now for want of a free thread slot, given the conversations that run a row
    /// of the record: the words of a turn held for it (Node's `slots` of `queuedStatus`).
    pub fn slotting(
        mut self,
        full: impl Fn(&str, &HashSet<String>) -> Option<String> + Send + 'static,
    ) -> Self {
        self.slots = Box::new(full);
        self
    }

    /// Which bots hold a Chief of Staff's powers, as the requester of a row says so (Node's `host.chiefOf`).
    pub fn chiefing(mut self, chief: impl Fn(&str) -> bool + Send + 'static) -> Self {
        self.chiefs = Box::new(chief);
        self
    }

    /// The words of the thread slot a bot lacks, if it lacks one, with no other row running.
    pub fn without_slot(&self, bot: &str) -> Option<String> {
        (self.slots)(bot, &HashSet::new())
    }

    /// What the host will not hand to a bot now (Node's `handoffLimit.refusal`): its words, given the bot, how much
    /// hand-off work is open, and whether a person (`"user"`) or no one (`"outside"`) started the request.
    pub fn limiting(
        mut self,
        refusal: impl Fn(&str, &dyn Fn() -> usize, &str) -> Option<String> + Send + 'static,
    ) -> Self {
        self.limiter = Box::new(refusal);
        self
    }

    /// The name a refusal calls the asker by, given the request it already waits on and that request's own requester's row.
    pub fn naming(mut self, name: impl Fn(&Rec, Option<&Rec>) -> String + Send + 'static) -> Self {
        self.naming = Box::new(name);
        self
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    fn now(&self) -> u64 {
        (self.now)()
    }

    fn event<'a>(&self, kind: &'a str, detail: Option<String>) -> Event<'a> {
        Event {
            kind,
            detail,
            at: self.now(),
        }
    }

    fn get(&self, id: &str) -> io::Result<Option<Rec>> {
        self.store.get(id)
    }

    fn lineage(&self, node: &Rec) -> io::Result<Vec<Rec>> {
        let mut out = vec![node.clone()];
        let mut seen: HashSet<String> = HashSet::from([text(node, "id").to_owned()]);
        let mut current = node.clone();
        while let Some(parent) = current.get("parentId").and_then(Value::as_str) {
            let Some(next) = self.get(parent)? else { break };
            if !seen.insert(text(&next, "id").to_owned()) {
                return Err(io::Error::other("Invalid assignment ancestry"));
            }
            out.insert(0, next.clone());
            current = next;
        }
        Ok(out)
    }

    /// A requesting turn begins: the root, already running (coordinator `beginTurn`, runtime `begin`).
    pub fn begin_turn(&self, req: BeginTurn) -> io::Result<Rec> {
        if let Some(existing) = self.get(&req.id)? {
            return Ok(existing);
        }
        let now = self.now();
        let mut requester = req
            .opener
            .requester
            .as_object()
            .cloned()
            .unwrap_or_default();
        requester
            .entry("botId")
            .or_insert_with(|| json!(req.address.bot_id));
        requester
            .entry("threadId")
            .or_insert_with(|| json!(req.address.thread_id));
        let chief = (self.chiefs)(requester.get("botId").and_then(Value::as_str).unwrap_or(""));
        requester.insert("chief".into(), json!(chief));
        let poll = req.opener.requester["kind"] == "external_runtime";
        let mut destination = json!({
            "kind": if req.address.group_id.is_some() { "room_thread" } else { "standing_thread" },
            "threadId": req.address.thread_id,
        });
        if let Some(group) = &req.address.group_id {
            destination["groupId"] = json!(group);
        }
        let mut root = Rec::new();
        for (key, value) in [
            ("id", json!(req.id)),
            ("rootId", json!(req.id)),
            ("depth", json!(0)),
            ("origin", req.opener.origin),
            ("requester", Value::Object(requester)),
            (
                "assignee",
                json!({"botId": req.address.bot_id, "destination": destination}),
            ),
            ("mode", json!("work")),
            ("reply", json!(if poll { "poll" } else { "resume" })),
            (
                "brief",
                json!(clip(&clip(&req.brief, BRIEF_MAX), BRIEF_MAX)),
            ),
            ("status", json!("running")),
            ("level", json!(req.level)),
            ("levelSource", json!("own")),
            ("executions", json!(1)),
            ("restarts", json!(0)),
            ("createdAt", json!(now)),
            ("startedAt", json!(now)),
            ("lastActivityAt", json!(now)),
            ("result", json!("")),
            ("rework", json!(false)),
            (
                "budgets",
                json!({"since": now, "requests": 0, "executions": 1, "wakes": 0, "total": 1}),
            ),
            ("version", json!(1)),
        ] {
            root.insert(key.into(), value);
        }
        if let Some(run) = req.goal_run_id {
            root.insert("goalRunId".into(), json!(run));
        }
        let level = text(&root, "level").to_owned();
        self.store.transaction(|| {
            self.store.insert(
                &root,
                &Event {
                    kind: "enqueued",
                    detail: Some("queued: root".into()),
                    at: now,
                },
            )?;
            self.store.update(
                &root,
                Some(&Event {
                    kind: "started",
                    detail: Some(format!("running: turn 1 (host), level {level}")),
                    at: now,
                }),
            )
        })?;
        Ok(root)
    }

    /// The requesting turn is over (`endTurn`): what it handed out is still to come, or it settles.
    pub fn end_turn(&self, id: &str, end: &TurnEnd) -> io::Result<()> {
        let Some(mut n) = self.get(id)? else {
            return Ok(());
        };
        if n.contains_key("parentId") || text(&n, "status") != "running" {
            return Ok(());
        }
        self.settle_turn(&mut n, end, None)
    }

    /// Hand work to a teammate from a running node (`coordinator.enqueue` over `runtime.enqueue`).
    pub fn enqueue(&self, req: Enqueue) -> Result<Handoff, EnqueueError> {
        let fail =
            |error: io::Error| EnqueueError(format!("The request could not be recorded: {error}"));
        let parent = self
            .get(&req.generation)
            .map_err(fail)?
            .ok_or_else(|| EnqueueError(NO_TURN.into()))?;
        if text(&parent, "status") != "running" {
            return Err(EnqueueError(NOT_RUNNING.into()));
        }
        let speaks = |a: &Rec, who: &Address| {
            at(a, &["assignee", "destination", "groupId"])
                .and_then(|v| v.as_str().map(str::to_owned))
                == who.group_id
                && at(a, &["assignee", "destination", "threadId"])
                    .is_some_and(|v| v == who.thread_id.as_str())
                && at(a, &["assignee", "botId"]).is_some_and(|v| v == who.bot_id.as_str())
        };
        if !speaks(&parent, &req.source) {
            return Err(EnqueueError(WRONG_SPEAKER.into()));
        }
        if req.target.group_id.is_some() {
            return Err(EnqueueError(
                "Work for a room is not recorded here yet".into(),
            ));
        }
        let brief = clip(&req.text, BRIEF_MAX);
        let lineage = self.lineage(&parent).map_err(fail)?;
        let mode = req.mode.as_str();
        let wanted = if mode == "notify" {
            "none"
        } else {
            req.reply.as_deref().unwrap_or("resume")
        };
        let root = lineage[0].clone();
        let reply = if wanted == "none" {
            "none"
        } else if text(&root, "reply") == "poll" {
            "poll"
        } else {
            wanted
        };
        let own = req.own_thread
            && !req.standing
            && lineage.last().is_some_and(|requester| {
                text_at(requester, &["assignee", "botId"]) == req.target.bot_id
                    && at(requester, &["assignee", "destination", "groupId"]).is_none()
            })
            && !lineage.iter().any(|a| {
                text_at(a, &["assignee", "destination", "threadId"]) == req.target.thread_id
            });
        let answers_sender = mode == "notify"
            && text(&parent, "reply") == "none"
            && at(&parent, &["requester", "botId"])
                .is_some_and(|v| v == req.target.bot_id.as_str())
            && at(&parent, &["requester", "threadId"])
                .is_some_and(|v| v == req.target.thread_id.as_str())
            && at(&parent, &["assignee", "destination", "groupId"]).is_none();
        let ancestors = &lineage[..lineage.len() - usize::from(own)];
        if !answers_sender
            && reply == "resume"
            && ancestors.iter().any(|a| {
                at(a, &["assignee", "botId"]).is_some_and(|v| v == req.target.bot_id.as_str())
            })
        {
            return Err(EnqueueError(ANCESTOR.into()));
        }
        if self.stopped_for(&root, &req.target.bot_id) {
            return Err(EnqueueError(STOPPED_AGAIN.into()));
        }
        let siblings = self.store.children(text(&parent, "id")).map_err(fail)?;
        let direct_to_target = |c: &&Rec| {
            at(c, &["assignee", "botId"]).is_some_and(|v| v == req.target.bot_id.as_str())
                && at(c, &["assignee", "destination", "groupId"]).is_none()
        };
        let same = |c: &&Rec| {
            direct_to_target(c)
                && text(c, "brief") == brief
                && text(c, "mode") == mode
                && (!own
                    || at(c, &["assignee", "destination", "threadId"])
                        .is_some_and(|v| v == req.target.thread_id.as_str()))
        };
        if let Some(existing) = siblings.iter().rfind(same)
            && !(req.rework && is_terminal(existing))
        {
            return Ok(Handoff {
                node: existing.clone(),
                duplicate: true,
            });
        }
        let open = || {
            self.store
                .all(&Filter {
                    non_terminal: true,
                    ..Filter::default()
                })
                .map_or(0, |rows| {
                    rows.iter()
                        .filter(|row| row.contains_key("parentId"))
                        .count()
                })
        };
        let from = if at(&parent, &["origin", "kind"]).is_some_and(|kind| kind == "person") {
            "user"
        } else {
            "outside"
        };
        if let Some(limited) = (self.limiter)(&req.target.bot_id, &open, from) {
            return Err(EnqueueError(limited));
        }
        if mode == "work"
            && !req.rework
            && !own
            && siblings.iter().any(|c| {
                text(c, "mode") == "work"
                    && direct_to_target(&c)
                    && text(c, "status") == "completed"
            })
        {
            return Err(EnqueueError(ALREADY_COMPLETED.into()));
        }
        let waiting = if own || mode == "notify" {
            None
        } else {
            self.waiting_on(&req.source, &req.target).map_err(fail)?
        };
        if let Some((request, waits, here)) = waiting {
            let asker = (self.naming)(&request, Some(&waits));
            return Err(EnqueueError(crossed(&asker, &request, here)));
        }
        let mut requester = Rec::new();
        requester.insert("kind".into(), json!("bot_turn"));
        requester.insert(
            "botId".into(),
            json!(text_at(&parent, &["assignee", "botId"])),
        );
        requester.insert(
            "threadId".into(),
            json!(text_at(&parent, &["assignee", "destination", "threadId"])),
        );
        let chief = (self.chiefs)(&text_at(&parent, &["assignee", "botId"]));
        requester.insert("chief".into(), json!(chief));
        if text(&parent, "id") == text(&root, "id")
            && let Some(run) = at(&root, &["requester", "runId"])
        {
            requester.insert("runId".into(), run);
        }
        let assignee = json!({
            "botId": req.target.bot_id,
            "destination": {
                "kind": if req.standing { "standing_thread" } else { "work_thread" },
                "threadId": req.target.thread_id,
            },
        });
        self.admit(
            &parent, &root, requester, assignee, &req, &brief, mode, reply,
        )
    }

    /// Direct work `asker` handed to `bot` and still waits on: an open request whose requesting turn is still open, held in the
    /// conversation `bot` asks from or waiting in the one the new request goes to. A request held here wins over one waiting there.
    fn waiting_on(&self, bot: &Address, asker: &Address) -> io::Result<Option<(Rec, Rec, bool)>> {
        let mut there = None;
        for request in self.store.all(&Filter {
            non_terminal: true,
            ..Filter::default()
        })? {
            if at(&request, &["assignee", "botId"]).is_none_or(|v| v != bot.bot_id.as_str())
                || at(&request, &["requester", "botId"]).is_none_or(|v| v != asker.bot_id.as_str())
                || text(&request, "reply") == "none"
                || at(&request, &["assignee", "destination", "groupId"]).is_some()
            {
                continue;
            }
            let here = at(&request, &["assignee", "destination", "threadId"])
                .is_some_and(|v| v == bot.thread_id.as_str());
            if !here
                && at(&request, &["requester", "threadId"])
                    .is_none_or(|v| v != asker.thread_id.as_str())
            {
                continue;
            }
            let Some(parent) = request
                .get("parentId")
                .and_then(Value::as_str)
                .map(|id| self.get(id))
                .transpose()?
                .flatten()
                .filter(|parent| !is_terminal(parent))
            else {
                continue;
            };
            if here {
                return Ok(Some((request, parent, true)));
            }
            there.get_or_insert((request, parent, false));
        }
        Ok(there)
    }

    #[allow(clippy::too_many_arguments)]
    fn admit(
        &self,
        parent: &Rec,
        root: &Rec,
        requester: Rec,
        assignee: Value,
        req: &Enqueue,
        brief: &str,
        mode: &str,
        reply: &str,
    ) -> Result<Handoff, EnqueueError> {
        let fail =
            |error: io::Error| EnqueueError(format!("The request could not be recorded: {error}"));
        let refuse = |reason: String| EnqueueError(reason);
        let now = self.now();
        let depth = parent["depth"].as_u64().unwrap_or(0) + 1;
        if depth > self.limits.depth {
            return Err(refuse(DEPTH.into()));
        }
        let mut root = root.clone();
        let same_call = match &req.fan_out {
            Some(call) => self
                .store
                .children(text(parent, "id"))
                .map_err(fail)?
                .iter()
                .any(|sibling| sibling.get("fanOut").and_then(Value::as_str) == Some(call)),
            None => false,
        };
        if !same_call
            && unattended(&root)
            && let Some(budget) = root.get("budgets")
            && budget["total"].as_u64().unwrap_or(0) >= self.limits.total_executions
        {
            let used = budget["total"].as_u64().unwrap_or(0);
            self.store
                .update(
                    &root,
                    Some(&self.event("budget", Some(format!("turns: {used} in all")))),
                )
                .map_err(fail)?;
            return Err(refuse(format!(
                "This request has started {} turns in all, the most one request may take, so this one was not sent. Nobody can reset that, the person included, so don't ask them to, and don't send it another way. Finish with what you have and say what is left undone.",
                self.limits.total_executions
            )));
        }
        if !same_call
            && let Some(budget) = root.get("budgets")
            && budget["requests"].as_u64().unwrap_or(0) + 1 > self.limits.requests
        {
            let used = budget["requests"].as_u64().unwrap_or(0);
            self.store
                .update(
                    &root,
                    Some(&self.event(
                        "budget",
                        Some(format!("requests: {used} since last progress")),
                    )),
                )
                .map_err(fail)?;
            return Err(refuse(format!(
                "This request reached its limit of {} hand-offs since any work last came back, so this one was not sent. The limit belongs to the request: nobody can reset it, the person included, so don't ask them to, and don't send it another way. If work is still out, end your turn: each result that comes back renews the limit and resumes you. If nothing is out, finish with what you have and say what is left undone.",
                self.limits.requests
            )));
        }
        let id = uuid::Uuid::new_v4().to_string();
        let mut node = Rec::new();
        node.insert("id".into(), json!(id));
        node.insert("rootId".into(), parent["rootId"].clone());
        node.insert("parentId".into(), parent["id"].clone());
        node.insert("depth".into(), json!(depth));
        node.insert("origin".into(), root["origin"].clone());
        node.insert("requester".into(), Value::Object(requester));
        node.insert("assignee".into(), assignee);
        node.insert("mode".into(), json!(mode));
        node.insert("reply".into(), json!(reply));
        node.insert("brief".into(), json!(brief));
        if let Some(done) = &req.done_when {
            node.insert("doneWhen".into(), json!(done));
        }
        for (key, value) in [
            ("status", json!("queued")),
            ("level", json!(req.own_level)),
            ("levelSource", json!("own")),
            ("executions", json!(0)),
            ("restarts", json!(0)),
            ("createdAt", json!(now)),
            ("lastActivityAt", json!(now)),
            ("result", json!("")),
            ("rework", json!(req.rework)),
        ] {
            node.insert(key.into(), value);
        }
        if let Some(call) = &req.fan_out {
            node.insert("fanOut".into(), json!(call));
        }
        node.insert("version".into(), json!(1));
        if let Some(problem) = (self.validate)(&node, Some(parent)) {
            return Err(refuse(problem));
        }
        self.store
            .transaction(|| {
                self.store
                    .insert(&node, &self.event("enqueued", Some("queued".into())))?;
                if !same_call && let Some(budget) = budgets(&mut root) {
                    bump(budget, "requests", 1);
                    self.store.update(&root, None)?;
                }
                Ok(())
            })
            .map_err(fail)?;
        Ok(Handoff {
            node,
            duplicate: false,
        })
    }

    /// One pass over what is due (Node's `tick`, without the windows that end work by time and without any turn):
    /// a root whose hand-offs all came back settles, and queued work that may start is claimed and recorded as started.
    /// Returns the ids it started; a turn that runs them is for the caller.
    pub fn tick(&self) -> io::Result<Vec<Turn>> {
        self.tick_for(&|_| true)
    }

    /// `mine`: the queued rows this caller can run. The others stay queued.
    pub fn tick_for(&self, mine: &dyn Fn(&str) -> bool) -> io::Result<Vec<Turn>> {
        let mut live = self.store.all(&Filter {
            non_terminal: true,
            ..Filter::default()
        })?;
        live.sort_by_key(|n| std::cmp::Reverse(n["depth"].as_u64().unwrap_or(0)));
        for snapshot in live {
            let Some(n) = self.get(text(&snapshot, "id"))? else {
                continue;
            };
            if is_terminal(&n) {
                continue;
            }
            let parent = match n.get("parentId").and_then(Value::as_str) {
                Some(id) => self.get(id)?,
                None => None,
            };
            if let Some(problem) = (self.validate)(&n, parent.as_ref()) {
                self.cancel_tree(&n, &problem, "failed", "refused")?;
            }
        }
        for id in self.unreported()? {
            if let Some(mut n) = self.get(&id)?
                && is_terminal(&n)
            {
                self.report(&mut n, false)?;
            }
        }
        for snapshot in self.store.all(&Filter {
            non_terminal: true,
            ..Filter::default()
        })? {
            if text(&snapshot, "status") != "waiting" {
                continue;
            }
            let Some(mut n) = self.get(text(&snapshot, "id"))? else {
                continue;
            };
            if text(&n, "status") != "waiting" {
                continue;
            }
            let Some(due) = self.resume_reason(&n)? else {
                continue;
            };
            if !n.contains_key("parentId")
                && (text(&n, "reply") == "poll" || self.nothing_to_answer(&n)?)
            {
                self.settle(&mut n, "completed", "done", None, false)?;
            } else {
                n.insert("status".into(), json!("resume"));
                self.store
                    .update(&n, Some(&self.event("resume_due", Some(due.to_owned()))))?;
            }
        }
        self.dispatch_due(mine)
    }

    /// The id of the event that began the turn this node last started; a restart's rerun anchors at the one before it.
    fn last_started_id(&self, id: &str) -> io::Result<i64> {
        let mut cut = 0;
        for event in self.store.events(id)?.iter().rev() {
            if event.kind == "restart_reconciled"
                && event
                    .detail
                    .as_deref()
                    .is_some_and(|d| d.contains(": rerun "))
            {
                cut += 1;
            } else if event.kind == "started" {
                if cut > 0 {
                    cut -= 1;
                    continue;
                }
                return Ok(event.id);
            }
        }
        Ok(0)
    }

    /// The hand-offs it handed out since its last turn began.
    fn children_since(&self, n: &Rec) -> io::Result<Vec<Rec>> {
        let since = self.last_started_id(text(n, "id"))?;
        let mut out = Vec::new();
        for child in self.store.children(text(n, "id"))? {
            if self
                .store
                .events(text(&child, "id"))?
                .first()
                .map_or(0, |event| event.id)
                > since
            {
                out.push(child);
            }
        }
        Ok(out)
    }

    /// Awaited hand-offs that ended since its last turn began: the news its next turn would bring.
    fn settled_since(&self, n: &Rec) -> io::Result<Vec<Rec>> {
        let since = self.last_started_id(text(n, "id"))?;
        let mut out = Vec::new();
        for child in awaited(self.store.children(text(n, "id"))?) {
            if is_terminal(&child)
                && self
                    .store
                    .events(text(&child, "id"))?
                    .last()
                    .map_or(0, |event| event.id)
                    > since
            {
                out.push(child);
            }
        }
        Ok(out)
    }

    /// A requester's teammates only said "noted": a turn would read that and do nothing. A routine's run and an
    /// outside runtime always take their turn: their last words are what they report.
    fn nothing_to_answer(&self, n: &Rec) -> io::Result<bool> {
        if !matches!(
            text_at(n, &["requester", "kind"]).as_str(),
            "person" | "bot_turn"
        ) {
            return Ok(false);
        }
        let news = self.settled_since(n)?;
        Ok(!news.is_empty()
            && news.iter().all(|c| {
                text(c, "status") == "completed" && c.get("statusOnly").is_some_and(|f| f == true)
            }))
    }

    /// Why a waiting node is due a turn: every teammate it waits on ended and was reported back. (A teammate parked on a
    /// question is not written by Rust, so that reason is not read.)
    fn resume_reason(&self, n: &Rec) -> io::Result<Option<&'static str>> {
        let kids = awaited(self.store.children(text(n, "id"))?);
        Ok((!kids.is_empty()
            && kids
                .iter()
                .all(|c| is_terminal(c) && c.contains_key("reportedAt")))
        .then_some("resume"))
    }

    fn unreported(&self) -> io::Result<Vec<String>> {
        Ok(self
            .store
            .all(&Filter::default())?
            .into_iter()
            .filter(|row| is_terminal(row) && !row.contains_key("reportedAt"))
            .map(|row| text(&row, "id").to_owned())
            .collect())
    }

    fn held(&self, id: &str, why: &str) -> io::Result<()> {
        let Some(n) = self.get(id)? else {
            return Ok(());
        };
        if is_terminal(&n)
            || self
                .held_for
                .borrow()
                .get(id)
                .is_some_and(|held| held == why)
        {
            return Ok(());
        }
        self.held_for
            .borrow_mut()
            .insert(id.to_owned(), why.to_owned());
        self.store
            .update(&n, Some(&self.event("held", Some(clip(why, DETAIL_MAX)))))
    }

    fn dispatch_due(&self, mine: &dyn Fn(&str) -> bool) -> io::Result<Vec<Turn>> {
        let live = self.store.all(&Filter {
            non_terminal: true,
            ..Filter::default()
        })?;
        let mut busy: HashSet<String> = live
            .iter()
            .filter(|n| text(n, "status") == "running")
            .map(|n| text_at(n, &["assignee", "destination", "threadId"]))
            .collect();
        let mut started = Vec::new();
        for snapshot in live {
            let due_wake = text(&snapshot, "status") == "resume";
            if !((text(&snapshot, "status") == "queued" || due_wake) && mine(text(&snapshot, "id")))
            {
                continue;
            }
            let Some(mut n) = self.get(text(&snapshot, "id"))? else {
                continue;
            };
            // A turn a restart cut, and one that carries on after a step cap, are for a turn to take up, not for this.
            if !matches!(text(&n, "status"), "queued" | "resume")
                || n.contains_key("continuation")
                || n.get("restart").is_some()
            {
                continue;
            }
            if due_wake && self.resume_reason(&n)?.is_none() {
                n.insert("status".into(), json!("waiting"));
                self.store.update(
                    &n,
                    Some(&self.event(
                        "waiting",
                        Some("waiting: nothing left to resume for".into()),
                    )),
                )?;
                continue;
            }
            let id = text(&n, "id").to_owned();
            let thread = text_at(&n, &["assignee", "destination", "threadId"]);
            let engaged = (self.engaged)(&thread);
            if busy.contains(&thread) || engaged {
                self.held(
                    &id,
                    if self.hosted {
                        "waiting for an earlier turn in that thread to finish"
                    } else {
                        "an earlier turn in its conversation is running"
                    },
                )?;
                continue;
            }
            if at(&n, &["assignee", "destination", "groupId"]).is_none()
                && let Some(why) = (self.slots)(&text_at(&n, &["assignee", "botId"]), &busy)
            {
                self.held(&id, &why)?;
                continue;
            }
            let parent = match n.get("parentId").and_then(Value::as_str) {
                Some(parent) => self.get(parent)?,
                None => None,
            };
            let group = at(&n, &["assignee", "destination", "groupId"]);
            if let (Some(parent), Some(group)) = (&parent, &group)
                && text(parent, "status") == "running"
                && at(parent, &["assignee", "destination", "groupId"]).as_ref() == Some(group)
            {
                self.held(&id, "its requester's turn in the room is running")?;
                continue;
            }
            let root = if n.contains_key("parentId") {
                self.get(text(&n, "rootId"))?
            } else {
                Some(n.clone())
            };
            if let Some(root) = &root {
                let total = root
                    .get("budgets")
                    .map(|b| b["total"].as_u64().unwrap_or(0))
                    .unwrap_or(0);
                if unattended(root)
                    && !(due_wake && text(root, "id") == text(&n, "id"))
                    && root.get("budgets").is_some()
                    && total + 1 > self.limits.total_executions
                {
                    self.cancel_tree(
                        root,
                        &format!(
                            "{} turns in all, the most one request may take",
                            self.limits.total_executions
                        ),
                        "failed",
                        "budget",
                    )?;
                    continue;
                }
                if !due_wake
                    && root.get("budgets").is_some_and(|b| {
                        b["executions"].as_u64().unwrap_or(0) + 1 > self.limits.executions
                    })
                {
                    self.cancel_tree(
                        &n,
                        &format!("{} turns without progress", self.limits.executions),
                        "failed",
                        "budget",
                    )?;
                    continue;
                }
            }
            if let Some(problem) = (self.validate)(&n, parent.as_ref()) {
                self.cancel_tree(&n, &problem, "failed", "refused")?;
                continue;
            }
            if let Some(turn) = self.dispatch(&id)? {
                busy.insert(thread);
                started.push(turn);
            }
        }
        Ok(started)
    }

    /// Takes one queued row, or one asker whose teammates came back, and records it as started. Read again inside the
    /// write, so two writers never both take it.
    fn dispatch(&self, id: &str) -> io::Result<Option<Turn>> {
        let now = self.now();
        self.store.transaction(|| {
            let Some(mut n) = self.get(id)? else {
                return Ok(None);
            };
            let resumed = text(&n, "status") == "resume";
            if !resumed && text(&n, "status") != "queued" {
                return Ok(None);
            }
            let mut root = if n.contains_key("parentId") {
                match self.get(text(&n, "rootId"))? {
                    Some(root) => root,
                    None => return Ok(None),
                }
            } else {
                n.clone()
            };
            let mut settled = Vec::new();
            let mut delivered = Vec::new();
            if resumed {
                let children = self.store.children(id)?;
                settled = awaited(children.clone())
                    .into_iter()
                    .filter(is_terminal)
                    .collect();
                let ids: HashSet<&str> = children.iter().map(|c| text(c, "id")).collect();
                delivered = self
                    .store
                    .inbox(
                        &Owner {
                            thread_id: Some(text_at(&n, &["assignee", "destination", "threadId"])),
                            ..Owner::default()
                        },
                        true,
                    )?
                    .into_iter()
                    .filter(|item| ids.contains(item.assignment_id.as_str()))
                    .map(|item| item.id)
                    .collect();
                for child in &mut settled {
                    let mut mark = json!({"at": now});
                    if let Some(problem) = (self.validate)(child, Some(&n)) {
                        mark["withheld"] = json!(problem);
                    }
                    child.insert("delivered".into(), mark);
                }
            }
            n.insert("status".into(), json!("running"));
            n.insert("startedAt".into(), json!(now));
            let executions = n["executions"].as_u64().unwrap_or(0) + 1;
            n.insert("executions".into(), json!(executions));
            n.insert("lastActivityAt".into(), json!(now));
            n.shift_remove("continuation");
            n.shift_remove("cards");
            n.shift_remove("carrying");
            let same = text(&root, "id") == text(&n, "id");
            if !same {
                root.insert("lastActivityAt".into(), json!(now));
            }
            if let Some(budget) = budgets(if same { &mut n } else { &mut root }) {
                bump(budget, "executions", 1);
                bump(budget, "total", 1);
            }
            let level = text(&n, "level").to_owned();
            self.store
                .update(&n, Some(&self.event("admitted", Some("admitted".into()))))?;
            self.store.update(
                &n,
                Some(&self.event(
                    "started",
                    Some(format!(
                        "running: turn {executions}{}, level {level}",
                        if resumed { " (resume)" } else { "" }
                    )),
                )),
            )?;
            if !same {
                self.store.update(&root, None)?;
            }
            for child in &settled {
                self.store.update(child, None)?;
            }
            self.store.mark_delivered(&delivered, now)?;
            self.held_for.borrow_mut().remove(id);
            self.carried.borrow_mut().insert(
                id.to_owned(),
                settled.iter().map(|c| text(c, "id").to_owned()).collect(),
            );
            Ok(Some(Turn {
                id: id.to_owned(),
                resumed,
                settled,
            }))
        })
    }

    /// A dispatched turn ended: the node settles from what it ended with.
    pub fn turn_ended(&self, id: &str, end: &TurnEnd) -> io::Result<()> {
        let Some(mut n) = self.get(id)? else {
            return Ok(());
        };
        if text(&n, "status") != "running" {
            return Ok(());
        }
        let carried = self.carried.borrow_mut().remove(id).unwrap_or_default();
        self.settle_turn(&mut n, end, Some(&carried))
    }

    fn settle_turn(
        &self,
        n: &mut Rec,
        end: &TurnEnd,
        live: Option<&HashSet<String>>,
    ) -> io::Result<()> {
        let now = self.now();
        n.shift_remove("restart");
        for key in ["answer", "answeredBy", "carrying"] {
            n.shift_remove(key);
        }
        let parent = match n.get("parentId").and_then(Value::as_str) {
            Some(id) => self.get(id)?,
            None => None,
        };
        if let Some(problem) = (self.validate)(n, parent.as_ref()) {
            return self.settle(n, "failed", "refused", Some(&problem), false);
        }
        if let Some(evidence) = &end.evidence {
            n.insert("evidence".into(), evidence.clone());
        }
        let root = if n.contains_key("parentId") {
            self.get(text(n, "rootId"))?
        } else {
            Some(n.clone())
        };
        n.shift_remove("guard");
        n.insert("result".into(), json!(clip(&end.text, RESULT_MAX)));
        let kids = awaited(self.store.children(text(n, "id"))?);
        let outstanding = live.is_some_and(|carried| {
            kids.iter()
                .any(|c| is_terminal(c) && !carried.contains(text(c, "id")))
        }) || kids.iter().any(|c| !is_terminal(c))
            || !awaited(self.children_since(n)?).is_empty();
        if outstanding {
            n.insert("status".into(), json!("waiting"));
            n.insert("lastActivityAt".into(), json!(now));
            let same = root.as_ref().is_none_or(|r| text(r, "id") == text(n, "id"));
            let mut root = if same { None } else { root };
            let outcome = if end.ok {
                "waiting".to_owned()
            } else {
                format!(
                    "waiting: turn {}",
                    if end.stalled {
                        "stalled"
                    } else {
                        "provider_error"
                    }
                )
            };
            // The requester's own row is the root when the node is one: it is renewed in place.
            if let Some(root) = root.as_mut() {
                if unattended(root) {
                    root.insert("lastActivityAt".into(), json!(now));
                } else {
                    renew(root, now);
                }
            } else if !unattended(n) {
                renew(n, now);
            } else {
                n.insert("lastActivityAt".into(), json!(now));
            }
            return self.store.transaction(|| {
                self.store
                    .update(n, Some(&self.event("waiting", Some(outcome))))?;
                if let Some(root) = &root {
                    self.store.update(root, None)?;
                }
                Ok(())
            });
        }
        let own_turn = !n.contains_key("parentId");
        n.shift_remove("usageLimit");
        if end.ok {
            self.settle(n, "completed", "done", None, own_turn)
        } else {
            let outcome = if end.stalled {
                "stalled"
            } else {
                "provider_error"
            };
            self.settle(n, "failed", outcome, None, own_turn)
        }
    }

    fn settle(
        &self,
        n: &mut Rec,
        status: &str,
        outcome: &str,
        detail: Option<&str>,
        own_turn: bool,
    ) -> io::Result<()> {
        if is_terminal(n) {
            return Ok(());
        }
        let now = self.now();
        n.insert("status".into(), json!(status));
        n.insert("outcome".into(), json!(outcome));
        n.insert("finishedAt".into(), json!(now));
        n.insert("lastActivityAt".into(), json!(now));
        match detail {
            Some(detail) => n.insert("outcomeDetail".into(), json!(clip(detail, DETAIL_MAX))),
            None => n.shift_remove("outcomeDetail"),
        };
        if let Some(detail) = detail {
            if status != "completed" && text(n, "result").is_empty() {
                n.insert("result".into(), json!(clip(detail, RESULT_MAX)));
            }
            if outcome == "refused" {
                n.insert("result".into(), json!(clip(detail, RESULT_MAX)));
                n.shift_remove("evidence");
            }
            if outcome == "budget" && detail != STOPPED_WITH_REQUEST {
                n.insert("result".into(), json!(clip(detail, RESULT_MAX)));
            }
        }
        for key in [
            "question",
            "decide",
            "answer",
            "answeredBy",
            "restart",
            "carrying",
        ] {
            n.shift_remove(key);
        }
        let kind = if status == "cancelled" {
            "cancelled"
        } else if outcome == "refused" {
            "refused"
        } else {
            "settled"
        };
        let mut root = if n.contains_key("parentId") {
            self.get(text(n, "rootId"))?
        } else {
            None
        };
        let said = match detail {
            Some(detail) => format!("{status}: {outcome} — {}", clip(detail, DETAIL_MAX)),
            None => format!("{status}: {outcome}"),
        };
        self.store.transaction(|| {
            self.store.update(n, Some(&self.event(kind, Some(said))))?;
            if let Some(root) = root.as_mut()
                && !is_terminal(root)
            {
                if status == "completed" || !unattended(root) {
                    renew(root, now);
                } else {
                    root.insert("lastActivityAt".into(), json!(now));
                    if status == "failed"
                        && outcome != "budget"
                        && outcome != "stopped"
                        && detail != Some(STOPPED_WITH_REQUEST)
                        && let Some(budget) = budgets(root)
                    {
                        bump(budget, "failed", 1);
                    }
                }
                self.store.update(root, None)?;
            }
            Ok(())
        })?;
        self.held_for.borrow_mut().remove(text(n, "id"));
        self.report(n, own_turn)?;
        if n.contains_key("parentId") {
            let failed = self
                .get(text(n, "rootId"))?
                .and_then(|root| root.get("budgets").and_then(|b| b["failed"].as_u64()))
                .unwrap_or(0);
            if failed >= self.limits.failed_in_a_row
                && let Some(root) = self.get(text(n, "rootId"))?
            {
                let last = n
                    .get("outcomeDetail")
                    .and_then(Value::as_str)
                    .unwrap_or_else(|| text(n, "result"));
                let tail = if last.is_empty() {
                    String::new()
                } else {
                    format!(". The last one: {}", clip(last, DETAIL_MAX / 2))
                };
                self.cancel_tree(
                    &root,
                    &format!(
                        "{failed} hand-offs in a row failed, so this request was stopped{tail}"
                    ),
                    "failed",
                    "budget",
                )?;
            }
        }
        Ok(())
    }

    fn report(&self, n: &mut Rec, own_turn: bool) -> io::Result<()> {
        if n.contains_key("reportedAt") {
            return Ok(());
        }
        let now = self.now();
        n.insert("reportedAt".into(), json!(now));
        self.store.update(
            n,
            Some(&self.event(
                "reported",
                Some(if own_turn { "own turn" } else { "reported" }.into()),
            )),
        )?;
        if n.contains_key("parentId") {
            let kind = if text(n, "outcome") == "stalled" {
                "stalled"
            } else {
                "settled"
            };
            self.wake(n, kind)?;
        }
        Ok(())
    }

    fn wake(&self, n: &mut Rec, kind: &str) -> io::Result<()> {
        if text(n, "reply") == "none" {
            return Ok(());
        }
        let now = self.now();
        let owned =
            |key: &str| at(n, &["requester", key]).and_then(|v| v.as_str().map(str::to_owned));
        let item = InboxRow {
            id: uuid::Uuid::new_v4().to_string(),
            owner_bot_id: owned("botId"),
            owner_thread_id: owned("threadId"),
            owner_run_id: owned("runId"),
            assignment_id: text(n, "id").to_owned(),
            kind: kind.to_owned(),
            created_at: now as i64,
            delivered_at: None,
        };
        let mut root = if n.contains_key("parentId") {
            self.get(text(n, "rootId"))?
        } else {
            Some(n.clone())
        };
        self.store.transaction(|| {
            self.store.add_inbox(&item)?;
            let mut over = false;
            let same = root
                .as_ref()
                .is_some_and(|r| text(r, "id") == text(n, "id"));
            if let Some(root) = root.as_mut()
                && let Some(budget) = budgets(root)
            {
                let wakes = bump(budget, "wakes", 1);
                over = wakes > self.limits.wakes;
                if !same {
                    let event = over.then(|| self.event("budget", Some(format!("wakes: {wakes}"))));
                    self.store.update(root, event.as_ref())?;
                }
            }
            self.store
                .update(n, Some(&self.event("woken", Some(kind.to_owned()))))?;
            if over && same {
                let wakes = n
                    .get("budgets")
                    .and_then(|b| b["wakes"].as_u64())
                    .unwrap_or(0);
                self.store.update(
                    n,
                    Some(&self.event("budget", Some(format!("wakes: {wakes}")))),
                )?;
            }
            Ok(())
        })
    }

    fn cancel_tree(&self, n: &Rec, reason: &str, status: &str, outcome: &str) -> io::Result<()> {
        for child in self.store.children(text(n, "id"))? {
            if is_terminal(&child) {
                continue;
            }
            if let Some(fresh) = self.get(text(&child, "id"))?
                && !is_terminal(&fresh)
            {
                self.cancel_tree(&fresh, STOPPED_WITH_REQUEST, status, outcome)?;
            }
        }
        if let Some(mut fresh) = self.get(text(n, "id"))?
            && !is_terminal(&fresh)
        {
            self.settle(&mut fresh, status, outcome, Some(reason), false)?;
        }
        Ok(())
    }

    fn stop_tree(&self, n: &Rec, reason: &str) -> io::Result<()> {
        let Some(mut fresh) = self.get(text(n, "id"))? else {
            return Ok(());
        };
        if is_terminal(&fresh) {
            return Ok(());
        }
        let children: Vec<Rec> = self
            .store
            .children(text(&fresh, "id"))?
            .into_iter()
            .filter(|c| !is_terminal(c))
            .collect();
        self.settle(&mut fresh, "cancelled", "stopped", Some(reason), false)?;
        for child in children {
            self.stop_tree(&child, STOPPED_WITH_REQUEST)?;
        }
        Ok(())
    }

    /// The person or the far place stopped the work of one conversation (`cancelDirect`): each live row aimed at it
    /// ends stopped, and what it handed on ends with it.
    pub fn cancel_direct(&self, thread: &str, reason: &str) -> io::Result<()> {
        for snapshot in self.store.all(&Filter {
            non_terminal: true,
            ..Filter::default()
        })? {
            if at(&snapshot, &["assignee", "destination", "groupId"]).is_none()
                && text_at(&snapshot, &["assignee", "destination", "threadId"]) == thread
                && let Some(n) = self.get(text(&snapshot, "id"))?
            {
                self.stop_tree(&n, reason)?;
            }
        }
        Ok(())
    }

    /// One hand-off is stopped by the person (`stopHandoff`); `None` for a row that is not a hand-off.
    pub fn stop_handoff(&self, id: &str) -> io::Result<Option<&'static str>> {
        let Some(n) = self.get(id)? else {
            return Ok(None);
        };
        if !n.contains_key("parentId") {
            return Ok(None);
        }
        if is_terminal(&n) {
            return Ok(Some("ended"));
        }
        let root = self.get(text(&n, "rootId"))?;
        let work: Vec<Rec> = self
            .subtree(&n)?
            .into_iter()
            .filter(|a| !is_terminal(a))
            .collect();
        self.stop_tree(&n, STOPPED_BY_USER)?;
        if let Some(root) = root {
            self.remember_stop(&root, &work, true)?;
        }
        Ok(Some("stopped"))
    }

    /// A turn this process was running is over without an answer, and is not resumed: the row and what it handed on
    /// end failed as interrupted.
    pub fn interrupted(&self, id: &str, reason: &str) -> io::Result<()> {
        match self.get(id)? {
            Some(n) if !is_terminal(&n) => self.cancel_tree(&n, reason, "failed", "interrupted"),
            _ => Ok(()),
        }
    }

    fn subtree(&self, start: &Rec) -> io::Result<Vec<Rec>> {
        let mut out = vec![start.clone()];
        let mut seen: HashSet<String> = HashSet::from([text(start, "id").to_owned()]);
        let mut next = 0;
        while next < out.len() {
            let id = text(&out[next], "id").to_owned();
            for child in self.store.children(&id)? {
                if seen.insert(text(&child, "id").to_owned()) {
                    out.push(child);
                }
            }
            next += 1;
        }
        Ok(out)
    }

    /// The person's stop, remembered: the bots whose work on this request it ended are not handed the same request
    /// again, unless the person asked again after the stop. A `scoped` stop holds for that one request's tree only.
    fn remember_stop(&self, root: &Rec, work: &[Rec], scoped: bool) -> io::Result<()> {
        let request = request_key(root);
        let mut bots = HashSet::new();
        for a in work {
            if self
                .get(text(a, "id"))?
                .is_some_and(|now| text(&now, "status") == "cancelled")
            {
                bots.insert(text_at(a, &["assignee", "botId"]));
            }
        }
        let at = self.now();
        let mut stops = self.stops.borrow_mut();
        while stops
            .first()
            .is_some_and(|first| at.saturating_sub(first.at) > STOP_MEMORY_MS)
        {
            stops.remove(0);
        }
        if bots.is_empty() {
            return Ok(());
        }
        if scoped {
            stops.push(Stop {
                at,
                request,
                bots,
                root_id: Some(text(root, "id").to_owned()),
            });
        } else if !request.is_empty() {
            stops.push(Stop {
                at,
                request,
                bots,
                root_id: None,
            });
        }
        Ok(())
    }

    fn stopped_for(&self, root: &Rec, bot: &str) -> bool {
        let request = request_key(root);
        let now = self.now();
        self.stops.borrow().iter().any(|stop| {
            stop.bots.contains(bot)
                && now.saturating_sub(stop.at) <= STOP_MEMORY_MS
                && match &stop.root_id {
                    Some(id) => id == text(root, "id"),
                    None => {
                        !request.is_empty()
                            && stop.request == request
                            && root["createdAt"].as_u64().unwrap_or(0) <= stop.at
                    }
                }
        })
    }

    /// The person stopped the requester's conversation, and stop means stop (`stopAwaitingDirect`): everything it
    /// handed out ends with it, and nothing resumes it. With no `reason` the stop is the person's and is remembered; a
    /// cut the system made (`reason` given) never is.
    pub fn stop_requester(&self, thread: &str, reason: Option<&str>) -> io::Result<()> {
        let cause = reason.unwrap_or(STOPPED_BY_USER);
        let live = self.store.all(&Filter {
            non_terminal: true,
            ..Filter::default()
        })?;
        let mut trees = Vec::new();
        if cause == STOPPED_BY_USER {
            for n in live
                .iter()
                .filter(|n| text_at(n, &["assignee", "destination", "threadId"]) == thread)
            {
                let work = self
                    .subtree(n)?
                    .into_iter()
                    .filter(|a| !is_terminal(a))
                    .collect::<Vec<_>>();
                trees.push((self.get(text(n, "rootId"))?, work));
            }
        }
        for snapshot in &live {
            if text_at(snapshot, &["assignee", "destination", "threadId"]) != thread {
                continue;
            }
            let Some(mut n) = self.get(text(snapshot, "id"))? else {
                continue;
            };
            if is_terminal(&n) {
                continue;
            }
            let children: Vec<Rec> = self
                .store
                .children(text(&n, "id"))?
                .into_iter()
                .filter(|c| !is_terminal(c))
                .collect();
            self.settle(&mut n, "cancelled", "stopped", Some(cause), false)?;
            for child in children {
                let unstarted = text(&child, "status") == "queued"
                    && (child["executions"].as_u64() == Some(0)
                        || child.get("restart").is_some_and(|r| r == "rerun"));
                let why = if !unstarted {
                    STOPPED_WITH_REQUEST
                } else if child.get("restart").is_some_and(|r| r == "rerun") {
                    STOPPED_BEFORE_RESUME
                } else {
                    STOPPED_BEFORE_START
                };
                self.stop_tree(&child, why)?;
            }
        }
        for (root, work) in trees {
            if let Some(root) = root {
                self.remember_stop(&root, &work, false)?;
            }
        }
        Ok(())
    }

    /// What a status read answers from (`assignment_status`): the row, its hand-offs, and what woke its requester.
    pub fn status(&self, id: &str) -> io::Result<Option<Status>> {
        let Some(assignment) = self.get(id)? else {
            return Ok(None);
        };
        let children = self.store.children(id)?;
        let about: HashSet<&str> = std::iter::once(id)
            .chain(children.iter().map(|c| text(c, "id")))
            .collect();
        let mut lanes: Vec<Owner> = Vec::new();
        for row in std::iter::once(&assignment).chain(children.iter()) {
            let owned = |key: &str| {
                at(row, &["requester", key]).and_then(|v| v.as_str().map(str::to_owned))
            };
            let lane = Owner {
                bot_id: owned("botId"),
                thread_id: owned("threadId"),
                run_id: owned("runId"),
            };
            if !lanes.iter().any(|seen| {
                (&seen.bot_id, &seen.thread_id, &seen.run_id)
                    == (&lane.bot_id, &lane.thread_id, &lane.run_id)
            }) {
                lanes.push(lane);
            }
        }
        let mut inbox: Vec<InboxRow> = Vec::new();
        for lane in &lanes {
            for item in self.store.inbox(lane, false)? {
                if about.contains(item.assignment_id.as_str())
                    && !inbox.iter().any(|seen| seen.id == item.id)
                {
                    inbox.push(item);
                }
            }
        }
        inbox.sort_by_key(|item| item.created_at);
        Ok(Some(Status {
            assignment,
            children,
            inbox,
        }))
    }

    /// The process restarted and Rust resumes no turn: every live row, deepest first, ends failed as interrupted with `reason`.
    pub fn restarted(&self, reason: &str) -> io::Result<()> {
        let mut live = self.store.all(&Filter {
            non_terminal: true,
            ..Filter::default()
        })?;
        live.sort_by_key(|n| std::cmp::Reverse(n["depth"].as_u64().unwrap_or(0)));
        for n in live {
            self.interrupted(text(&n, "id"), reason)?;
        }
        Ok(())
    }

    /// Everyone waiting on this owner's work, oldest first.
    pub fn inbox(&self, owner: &Owner) -> io::Result<Vec<InboxRow>> {
        self.store.inbox(owner, false)
    }
}

fn renew(root: &mut Rec, now: u64) {
    root.insert("lastActivityAt".into(), json!(now));
    if let Some(old) = root.get("budgets").cloned() {
        let mut fresh = serde_json::Map::new();
        for (key, value) in [
            ("since", json!(now)),
            ("requests", json!(0)),
            ("executions", json!(0)),
            ("wakes", json!(0)),
        ] {
            fresh.insert(key.into(), value);
        }
        if let Some(total) = old.get("total") {
            fresh.insert("total".into(), total.clone());
        }
        root.insert("budgets".into(), Value::Object(fresh));
    }
}

/// A request back to a bot that waits on the asker's answer would leave each waiting on the other.
fn crossed(asker: &str, request: &Rec, here: bool) -> String {
    let id = text(request, "id");
    if here {
        return format!(
            "@{asker} is already waiting on you: it handed you a request in this conversation (assignment {id}), and you have not finished it yet. Asking @{asker} for something now would leave each of you waiting on the other, so this was not sent. Answer that request here from what you know; once @{asker} has your answer, you can ask it again."
        );
    }
    let state = match text(request, "status") {
        "queued" => "that has not reached you yet",
        "running" => "you are answering it in another conversation now",
        _ => "you have not finished it yet",
    };
    format!(
        "@{asker} is already waiting on you: it handed you a request (assignment {id}), and {state}. Asking @{asker} for something now would leave each of you waiting on the other, so this was not sent. Answer the person here from what you know; @{asker}'s request reaches you in its own thread, and your answer there goes back to it. Once @{asker} has that answer, you can ask it again."
    )
}

/// The person's request a tree traces to, as one key: their own words. Empty when no person's line started it.
fn request_key(root: &Rec) -> String {
    if at(root, &["origin", "kind"]).is_none_or(|kind| kind != "person") {
        return String::new();
    }
    at(root, &["origin", "quote"])
        .and_then(|quote| quote.as_str().map(str::to_owned))
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn text_at(row: &Rec, path: &[&str]) -> String {
    at(row, path)
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Barrier};

    fn address(bot: &str, thread: &str) -> Address {
        Address {
            bot_id: bot.into(),
            thread_id: thread.into(),
            group_id: None,
        }
    }

    fn runtime_at(path: &std::path::Path) -> Runtime {
        Runtime::new(Store::open(path).unwrap(), Limits::default(), || 1_000)
    }

    fn handed_off(runtime: &Runtime) -> String {
        runtime
            .begin_turn(BeginTurn {
                id: "R1".into(),
                address: address("far", "R1"),
                brief: "do it".into(),
                level: "ask".into(),
                opener: Opener {
                    origin: json!({"kind": "person", "source": "peer"}),
                    requester: json!({"kind": "external_runtime", "runId": "R1"}),
                },
                goal_run_id: None,
            })
            .unwrap();
        let made = runtime
            .enqueue(Enqueue {
                source: address("far", "R1"),
                generation: "R1".into(),
                target: address("bot-1", "work-1"),
                text: "work".into(),
                mode: "work".into(),
                reply: Some("poll".into()),
                standing: true,
                done_when: None,
                own_level: "ask".into(),
                rework: false,
                fan_out: None,
                own_thread: false,
            })
            .ok()
            .unwrap();
        runtime
            .end_turn(
                "R1",
                &TurnEnd {
                    ok: true,
                    text: String::new(),
                    stalled: false,
                    evidence: None,
                },
            )
            .unwrap();
        made.node["id"].as_str().unwrap().to_owned()
    }

    #[test]
    fn a_runtime_db_of_a_version_this_build_does_not_know_is_refused_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runtime.db");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("PRAGMA user_version = 7").unwrap();
        drop(db);
        let error = Store::open(&path).err().expect("refused");
        assert!(error.to_string().contains("version 7"), "{error}");
        let db = rusqlite::Connection::open(&path).unwrap();
        let tables: i64 = db
            .query_row("SELECT count(*) FROM sqlite_master", [], |row| row.get(0))
            .unwrap();
        assert_eq!(tables, 0);
    }

    #[test]
    fn a_write_that_fails_part_way_leaves_the_previous_state() {
        let runtime = Runtime::new(Store::open_memory().unwrap(), Limits::default(), || 1_000);
        let id = handed_off(&runtime);
        let before = runtime.store().get(&id).unwrap().unwrap();
        let events = runtime.store().events(&id).unwrap().len();
        let outcome: io::Result<()> = runtime.store().transaction(|| {
            let mut changed = before.clone();
            changed.insert("status".into(), json!("running"));
            runtime
                .store()
                .update(&changed, Some(&runtime.event("started", None)))?;
            Err(io::Error::other("the disk went away"))
        });
        assert!(outcome.is_err());
        assert_eq!(runtime.store().get(&id).unwrap().unwrap(), before);
        assert_eq!(runtime.store().events(&id).unwrap().len(), events);
    }

    #[test]
    fn a_queued_row_the_caller_cannot_run_stays_queued() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = runtime_at(&dir.path().join("runtime.db"));
        let id = handed_off(&runtime);
        assert!(runtime.tick_for(&|_| false).unwrap().is_empty());
        let row = runtime.store().get(&id).unwrap().unwrap();
        assert_eq!(row["status"], "queued");
        assert_eq!(runtime.tick_for(&|one| one == id).unwrap().len(), 1);
    }

    #[test]
    fn two_writers_cannot_both_take_one_queued_row() {
        for _ in 0..20 {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("runtime.db");
            let id = handed_off(&runtime_at(&path));
            let gate = Arc::new(Barrier::new(2));
            let taken: Vec<usize> = (0..2)
                .map(|_| {
                    let (path, gate) = (path.clone(), gate.clone());
                    std::thread::spawn(move || {
                        let runtime = runtime_at(&path);
                        gate.wait();
                        runtime.tick().unwrap().len()
                    })
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(|writer| writer.join().unwrap())
                .collect();
            assert_eq!(taken.iter().sum::<usize>(), 1, "{taken:?}");
            let row = runtime_at(&path).store().get(&id).unwrap().unwrap();
            assert_eq!(row["executions"], 1);
        }
    }

    fn asking(runtime: &Runtime, id: &str, quote: &str) {
        runtime
            .begin_turn(BeginTurn {
                id: id.into(),
                address: address("bot-a", &format!("t-{id}")),
                brief: "ask".into(),
                level: "ask".into(),
                opener: Opener {
                    origin: json!({"kind": "person", "source": "chat", "quote": quote}),
                    requester: json!({"kind": "person"}),
                },
                goal_run_id: None,
            })
            .unwrap();
    }

    fn ask(runtime: &Runtime, from: &str, to: &str, text: &str) -> Result<Handoff, EnqueueError> {
        runtime.enqueue(Enqueue {
            source: address("bot-a", &format!("t-{from}")),
            generation: from.into(),
            target: address(to, &format!("w-{to}")),
            text: text.into(),
            mode: "work".into(),
            reply: None,
            standing: false,
            done_when: None,
            own_level: "ask".into(),
            rework: false,
            fan_out: None,
            own_thread: false,
        })
    }

    #[test]
    fn the_persons_stop_holds_for_a_day_and_not_longer() {
        let clock = Arc::new(std::sync::atomic::AtomicU64::new(1_000));
        let runtime = Runtime::new(Store::open_memory().unwrap(), Limits::default(), {
            let clock = clock.clone();
            move || clock.load(std::sync::atomic::Ordering::SeqCst)
        });
        asking(&runtime, "R1", "Ask Bob");
        asking(&runtime, "R2", "ask   bob");
        let first = ask(&runtime, "R1", "bot-b", "one").ok().unwrap();
        assert!(!first.duplicate);
        runtime.stop_requester("t-R1", None).unwrap();
        let held = ask(&runtime, "R2", "bot-b", "two").err().unwrap();
        assert!(
            held.0
                .starts_with("The person stopped this teammate's work")
        );
        clock.store(
            1_000 + STOP_MEMORY_MS + 1,
            std::sync::atomic::Ordering::SeqCst,
        );
        assert!(ask(&runtime, "R2", "bot-b", "two").is_ok());
    }

    #[test]
    fn a_restart_ends_every_live_row_with_the_reason_and_resumes_none() {
        let runtime = Runtime::new(Store::open_memory().unwrap(), Limits::default(), || 1_000);
        asking(&runtime, "R1", "ask");
        let child = ask(&runtime, "R1", "bot-b", "one").ok().unwrap();
        runtime
            .end_turn(
                "R1",
                &TurnEnd {
                    ok: true,
                    text: String::new(),
                    stalled: false,
                    evidence: None,
                },
            )
            .unwrap();
        assert_eq!(runtime.tick_for(&|_| false).unwrap().len(), 0);
        runtime.restarted("OpenMausBot restarted").unwrap();
        let live = runtime
            .store()
            .all(&Filter {
                non_terminal: true,
                ..Filter::default()
            })
            .unwrap();
        assert!(live.is_empty(), "{live:?}");
        let row = runtime
            .store()
            .get(child.node["id"].as_str().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(
            (row["status"].as_str(), row["outcome"].as_str()),
            (Some("failed"), Some("interrupted"))
        );
        assert_eq!(
            runtime.tick().unwrap().len(),
            0,
            "nothing starts after a restart ended it"
        );
    }

    #[test]
    fn what_a_status_read_shows_is_the_row_its_hand_offs_and_what_woke_the_asker() {
        let runtime = Runtime::new(Store::open_memory().unwrap(), Limits::default(), || 1_000);
        asking(&runtime, "R1", "ask");
        let child = ask(&runtime, "R1", "bot-b", "one").ok().unwrap();
        let child = child.node["id"].as_str().unwrap().to_owned();
        runtime
            .end_turn(
                "R1",
                &TurnEnd {
                    ok: true,
                    text: String::new(),
                    stalled: false,
                    evidence: None,
                },
            )
            .unwrap();
        for _ in runtime.tick_for(&|id| id != "R1").unwrap() {
            runtime
                .turn_ended(
                    &child,
                    &TurnEnd {
                        ok: true,
                        text: "yes".into(),
                        stalled: false,
                        evidence: None,
                    },
                )
                .unwrap();
        }
        runtime.tick_for(&|id| id != "R1").unwrap();
        let read = runtime.status("R1").unwrap().unwrap();
        assert_eq!(read.assignment["status"], "resume");
        assert_eq!(read.children.len(), 1);
        assert_eq!(read.inbox.len(), 1);
        assert_eq!(read.inbox[0].assignment_id, child);
        assert!(runtime.status("nobody").unwrap().is_none());
    }
}
