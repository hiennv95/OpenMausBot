//! The one coordinator record of this workspace (`runtime.db`), shared by the work other places hand in and the work
//! bots hand each other: two writers would each remember their own stops and holds and each cancel the other's rows.
use super::Reads;
use crate::workspace::claude_dispatch::Dispatch;
use omb_backend::runtime_record::{Limits, Rec, Runtime, Store};
use omb_backend::workspace_lease::WorkspaceLease;
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

struct Facts {
    hidden: bool,
    threads: HashSet<String>,
}

#[derive(Default)]
pub(in crate::workspace) struct Records {
    runtime: Mutex<Option<Runtime>>,
    roster: Arc<Mutex<HashMap<String, Facts>>>,
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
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
        self.refresh(reads);
        if let Some((bot, thread)) = planned
            && let Some(facts) = held(&self.roster).get_mut(bot)
        {
            facts.threads.insert(thread.to_owned());
        }
        let mut slot = held(&self.runtime);
        if slot.is_none() {
            let store = Store::open(&_lease.directory().join("runtime.db"))?;
            let (dispatch, roster) = (dispatch.clone(), self.roster.clone());
            *slot = Some(
                Runtime::new(store, Limits::default(), now)
                    .engaging(move |thread| dispatch.engaged(thread))
                    .validating(move |node, parent| problem(&held(&roster), node, parent)),
            );
        }
        act(slot.as_ref().expect("runtime opened"))
    }

    /// The name a bot answers to, for words that quote it.
    pub(super) fn name(reads: &Reads, bot: &str) -> Option<String> {
        let state = reads.app.workspace.state.lock().expect("workspace lock");
        let bots = state.snapshot["bots"].as_array()?;
        let found = bots.iter().find(|row| row["id"] == bot)?;
        found["name"].as_str().map(str::to_owned)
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn roster() -> HashMap<String, Facts> {
        HashMap::from([(
            "a".to_owned(),
            Facts {
                hidden: false,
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
