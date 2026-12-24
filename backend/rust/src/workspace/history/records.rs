//! The one coordinator record of this workspace (`runtime.db`), shared by the work other places hand in and the work
//! bots hand each other: two writers would each remember their own stops and holds and each cancel the other's rows.
use super::Reads;
use crate::workspace::claude_dispatch::Dispatch;
use omb_backend::runtime_record::{Limits, Rec, Runtime, Store};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

struct Facts {
    name: String,
    hidden: bool,
    chief: bool,
    threads: HashSet<String>,
    /// How many threads it may run at once when a bot starts the work.
    limit: usize,
}

#[derive(Default)]
pub(in crate::workspace) struct Records {
    runtime: Mutex<Option<Runtime>>,
    roster: Arc<Mutex<HashMap<String, Facts>>>,
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `maxConcurrentChildThreads` of pinned Node server/bot-thread-limits.ts without a bot's own number: the saved one, else
/// the machine's default, else the ceiling where Node's memory gate decides instead (this backend has none).
pub(super) fn thread_limit(directory: &Path) -> usize {
    let config: serde_json::Value = std::fs::read(directory.join("config.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    omb_backend::settings_status::bot_thread_limit(&config, &|name| std::env::var(name).ok())
        as usize
}

/// The bot's own `maxThreads`, which outranks the saved number.
pub(super) fn bot_limit(bot: &Value, saved: usize) -> usize {
    bot["maxThreads"].as_u64().map_or(saved, |own| own as usize)
}

fn now() -> u64 {
    crate::workspace::now_ms().unwrap_or(0)
}

fn thread_of(row: &Rec) -> &str {
    row["assignee"]["destination"]["threadId"]
        .as_str()
        .unwrap_or("")
}

/// What the host refuses to let a node run: the bot, or the conversation it runs in, is gone. Work handed in from
/// another place is checked where it is accepted.
fn problem(roster: &HashMap<String, Facts>, node: &Rec, parent: Option<&Rec>) -> Option<String> {
    let outside = |row: &Rec| {
        row.get("requester")
            .is_some_and(|requester| requester["kind"] == "external_runtime")
    };
    if outside(node) || node["assignee"]["destination"]["groupId"].is_string() {
        return None;
    }
    let bot = node["assignee"]["botId"].as_str().unwrap_or("");
    let Some(facts) = roster.get(bot).filter(|facts| !facts.hidden) else {
        return Some("The addressed agent no longer exists".to_owned());
    };
    if !facts.threads.contains(thread_of(node)) {
        return Some("Destination bot task no longer exists".to_owned());
    }
    let from = parent.filter(|from| !outside(from))?;
    let source = from["assignee"]["botId"].as_str().unwrap_or("");
    let gone = roster
        .get(source)
        .is_none_or(|facts| facts.hidden || !facts.threads.contains(thread_of(from)));
    gone.then(|| "Source membership or task was removed".to_owned())
}

impl Records {
    /// Runs `act` on the record under the workspace lease, after reading the bots as they are now.
    pub(super) fn with<T>(
        &self,
        reads: &Reads,
        lease: &WorkspaceLease,
        dispatch: &Dispatch,
        act: impl FnOnce(&Runtime) -> io::Result<T>,
    ) -> io::Result<T> {
        self.with_planned(reads, lease, dispatch, None, act)
    }

    /// As `with`, for a hand-off whose work thread `planned` (bot, thread) is only made once the record accepts it.
    pub(super) fn with_planned<T>(
        &self,
        reads: &Reads,
        _lease: &WorkspaceLease,
        dispatch: &Dispatch,
        planned: Option<(&str, &str)>,
        act: impl FnOnce(&Runtime) -> io::Result<T>,
    ) -> io::Result<T> {
        self.refresh(reads, _lease.directory());
        if let Some((bot, thread)) = planned
            && let Some(facts) = held(&self.roster).get_mut(bot)
        {
            facts.threads.insert(thread.to_owned());
        }
        let mut slot = held(&self.runtime);
        if slot.is_none() {
            let store = Store::open(&_lease.directory().join("runtime.db"))?;
            let (dispatch, roster) = (dispatch.clone(), self.roster.clone());
            let (engaged, valid, slots) = (dispatch.clone(), roster.clone(), roster.clone());
            *slot = Some(
                Runtime::new(store, Limits::default(), now)
                    .engaging(move |thread| engaged.engaged(thread))
                    .validating(move |node, parent| problem(&held(&valid), node, parent))
                    .chiefing(move |bot| held(&roster).get(bot).is_some_and(|facts| facts.chief))
                    .slotting(move |bot, running| {
                        let roster = held(&slots);
                        let facts = roster.get(bot)?;
                        let busy = facts
                            .threads
                            .iter()
                            .filter(|thread| dispatch.engaged(thread) || running.contains(*thread))
                            .count();
                        (busy >= facts.limit).then(|| {
                            format!(
                                "waiting for a free thread slot: {} is already running {busy} of {} threads at once",
                                facts.name, facts.limit
                            )
                        })
                    }),
            );
        }
        act(slot.as_ref().expect("runtime opened"))
    }

    /// Why a teammate's result may not reach its requester now (Node's `host.validate` on the pair), if it may not.
    pub(super) fn withheld(&self, child: &Rec, parent: &Rec) -> Option<String> {
        problem(&held(&self.roster), child, Some(parent))
    }

    /// The name a bot answers to, for words that quote it.
    pub(super) fn name(reads: &Reads, bot: &str) -> Option<String> {
        let state = reads.app.workspace.state.lock().expect("workspace lock");
        let bots = state.snapshot["bots"].as_array()?;
        let found = bots.iter().find(|row| row["id"] == bot)?;
        found["name"].as_str().map(str::to_owned)
    }

    fn refresh(&self, reads: &Reads, directory: &Path) {
        let limit = thread_limit(directory);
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
                        name: bot["name"].as_str().unwrap_or("that teammate").to_owned(),
                        limit: bot_limit(bot, limit),
                        hidden: bot["hidden"] == true,
                        chief: bot["chiefOfStaff"] == true
                            || bot["defaultBot"].as_object().is_some_and(|me| {
                                me.get("person")
                                    .and_then(Value::as_str)
                                    .is_none_or(|person| person.trim().is_empty())
                            }),
                        threads: tasks
                            .iter()
                            .filter_map(|task| task["threadId"].as_str().map(str::to_owned))
                            .collect(),
                    },
                ))
            })
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn roster() -> HashMap<String, Facts> {
        HashMap::from([(
            "a".to_owned(),
            Facts {
                name: "a".to_owned(),
                limit: 3,
                hidden: false,
                chief: false,
                threads: HashSet::from(["t".to_owned()]),
            },
        )])
    }

    fn row(bot: &str, thread: &str) -> Rec {
        let mut row = Rec::new();
        row.insert(
            "assignee".into(),
            json!({"botId": bot, "destination": {"threadId": thread}}),
        );
        row
    }

    #[test]
    fn a_gone_bot_or_thread_is_named_and_work_from_another_place_is_not_judged() {
        let roster = roster();
        assert_eq!(problem(&roster, &row("a", "t"), None), None);
        assert_eq!(
            problem(&roster, &row("b", "t"), None).as_deref(),
            Some("The addressed agent no longer exists")
        );
        assert_eq!(
            problem(&roster, &row("a", "u"), None).as_deref(),
            Some("Destination bot task no longer exists")
        );
        assert_eq!(
            problem(&roster, &row("a", "t"), Some(&row("a", "u"))).as_deref(),
            Some("Source membership or task was removed")
        );
        let mut outside = row("b", "u");
        outside.insert("requester".into(), json!({"kind": "external_runtime"}));
        assert_eq!(problem(&roster, &outside, None), None);
    }
}
