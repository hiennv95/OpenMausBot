use super::STOPPED_WITH_REQUEST;
use super::schema::Rec;
use super::store::{Event, Filter, InboxRow, Owner, Store};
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
}

type Validate = Box<dyn Fn(&Rec, Option<&Rec>) -> Option<String> + Send>;

pub struct Runtime {
    store: Store,
    limits: Limits,
    now: Box<dyn Fn() -> u64 + Send>,
    validate: Validate,
    engaged: Box<dyn Fn(&str) -> bool + Send>,
    held_for: RefCell<HashMap<String, String>>,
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
            held_for: RefCell::new(HashMap::new()),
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
        requester.insert("chief".into(), json!(false));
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
        self.settle_turn(&mut n, end, false)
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
        let answers_sender = mode == "notify"
            && text(&parent, "reply") == "none"
            && at(&parent, &["requester", "botId"])
                .is_some_and(|v| v == req.target.bot_id.as_str())
            && at(&parent, &["requester", "threadId"])
                .is_some_and(|v| v == req.target.thread_id.as_str())
            && at(&parent, &["assignee", "destination", "groupId"]).is_none();
        let ancestors = &lineage;
        let ancestor = ancestors.iter().any(|a| {
            at(a, &["assignee", "botId"]).is_some_and(|v| v == req.target.bot_id.as_str())
        });
        if !answers_sender && reply == "resume" && ancestor {
            return Err(EnqueueError(ANCESTOR.into()));
        }
        let siblings = self.store.children(text(&parent, "id")).map_err(fail)?;
        let same = |c: &&Rec| {
            at(c, &["assignee", "botId"]).is_some_and(|v| v == req.target.bot_id.as_str())
                && at(c, &["assignee", "destination", "groupId"]).is_none()
                && text(c, "brief") == brief
                && text(c, "mode") == mode
        };
        if let Some(existing) = siblings.iter().rfind(same) {
            return Ok(Handoff {
                node: existing.clone(),
                duplicate: true,
            });
        }
        if mode == "work"
            && siblings.iter().any(|c| {
                text(c, "mode") == "work"
                    && at(c, &["assignee", "botId"])
                        .is_some_and(|v| v == req.target.bot_id.as_str())
                    && at(c, &["assignee", "destination", "groupId"]).is_none()
                    && text(c, "status") == "completed"
            })
        {
            return Err(EnqueueError(ALREADY_COMPLETED.into()));
        }
        let waiting = self.waiting_on(&req.source, &req.target).map_err(fail)?;
        if waiting && mode != "notify" {
            return Err(EnqueueError(
                "That teammate is already waiting on this one".into(),
            ));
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
        requester.insert("chief".into(), json!(false));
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

    fn waiting_on(&self, bot: &Address, asker: &Address) -> io::Result<bool> {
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
            let Some(parent) = request.get("parentId").and_then(Value::as_str) else {
                continue;
            };
            if self
                .get(parent)?
                .is_some_and(|parent| !is_terminal(&parent))
            {
                return Ok(true);
            }
        }
        Ok(false)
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
            return Err(refuse(format!(
                "Assignment depth limit reached ({})",
                self.limits.depth
            )));
        }
        let mut root = root.clone();
        if unattended(&root)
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
                "Request budget exhausted: {} turns in all",
                self.limits.total_executions
            )));
        }
        if let Some(budget) = root.get("budgets")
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
                "Request budget exhausted: {} requests without progress",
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
            ("rework", json!(false)),
            ("version", json!(1)),
        ] {
            node.insert(key.into(), value);
        }
        if let Some(problem) = (self.validate)(&node, Some(parent)) {
            return Err(refuse(problem));
        }
        self.store
            .transaction(|| {
                self.store
                    .insert(&node, &self.event("enqueued", Some("queued".into())))?;
                if let Some(budget) = budgets(&mut root) {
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
        for snapshot in self.store.all(&Filter {
            non_terminal: true,
            ..Filter::default()
        })? {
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
            let kids = awaited(self.store.children(text(&n, "id"))?);
            if !kids.is_empty()
                && kids
                    .iter()
                    .all(|c| is_terminal(c) && c.contains_key("reportedAt"))
                && !n.contains_key("parentId")
                && text(&n, "reply") == "poll"
            {
                self.settle(&mut n, "completed", "done", None, false)?;
            }
        }
        self.dispatch_due(mine)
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
            if text(&snapshot, "status") != "queued" || !mine(text(&snapshot, "id")) {
                continue;
            }
            let Some(n) = self.get(text(&snapshot, "id"))? else {
                continue;
            };
            // A turn a restart cut, and one that carries on after a step cap, are for a turn to take up, not for this.
            if text(&n, "status") != "queued"
                || n.contains_key("continuation")
                || n.get("restart").is_some()
            {
                continue;
            }
            let id = text(&n, "id").to_owned();
            let thread = text_at(&n, &["assignee", "destination", "threadId"]);
            if busy.contains(&thread) || (self.engaged)(&thread) {
                self.held(&id, "an earlier turn in its conversation is running")?;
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
                if root.get("budgets").is_some_and(|b| {
                    b["executions"].as_u64().unwrap_or(0) + 1 > self.limits.executions
                }) {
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
            if self.dispatch(&id)? {
                busy.insert(thread);
                started.push(Turn { id });
            }
        }
        Ok(started)
    }

    /// Takes one queued row and records it as started. Read again inside the write, so two writers never both take it.
    fn dispatch(&self, id: &str) -> io::Result<bool> {
        let now = self.now();
        self.store.transaction(|| {
            let Some(mut n) = self.get(id)? else {
                return Ok(false);
            };
            if text(&n, "status") != "queued" {
                return Ok(false);
            }
            let mut root = if n.contains_key("parentId") {
                match self.get(text(&n, "rootId"))? {
                    Some(root) => root,
                    None => return Ok(false),
                }
            } else {
                n.clone()
            };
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
            if let Some(budget) = budgets(&mut root) {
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
                    Some(format!("running: turn {executions}, level {level}")),
                )),
            )?;
            if !same {
                self.store.update(&root, None)?;
            }
            self.held_for.borrow_mut().remove(id);
            Ok(true)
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
        self.settle_turn(&mut n, end, true)
    }

    fn settle_turn(&self, n: &mut Rec, end: &TurnEnd, live: bool) -> io::Result<()> {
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
        let outstanding =
            (live && kids.iter().any(is_terminal)) || kids.iter().any(|c| !is_terminal(c));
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
        self.stop_tree(&n, super::STOPPED_BY_USER)?;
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
}
