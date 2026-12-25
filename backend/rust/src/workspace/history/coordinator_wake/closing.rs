//! A standing work thread that closed while something there still waited on the person goes to the archive once nothing
//! does (pinned Node server/host/finished-work.ts `createHandedClose`). The mark is `openedBy.closesAt`, on the task.
use super::handoff::{bot_of, working};
use super::{Coordinator, held};
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// What a due task still needs, once nothing holds it: the mark gone and, unless the person kept it, the archive.
struct Due {
    bot: String,
    thread: String,
    opened: Value,
    archive: Option<Value>,
}

fn due(bot: &Value, task: &Value, now: u64) -> Option<Due> {
    let opened = task.get("openedBy")?;
    let closed = task.get("closedBy")?;
    if opened["kind"] != "work"
        || closed["botId"] != opened["botId"]
        || opened["closesAt"].as_u64().is_none_or(|at| at > now)
    {
        return None;
    }
    let may_archive = !task["archivedAt"].is_number()
        && opened["roomLane"] != true
        && task["pinned"] != true
        && task["projectId"].is_null();
    if may_archive && (task["unread"] == true || task["activity"] == "waiting-on-you") {
        return None;
    }
    let mut kept = opened.clone();
    kept.as_object_mut()?.remove("closesAt");
    Some(Due {
        bot: bot["id"].as_str()?.to_owned(),
        thread: task["threadId"].as_str()?.to_owned(),
        opened: kept,
        archive: may_archive.then(|| closed["at"].clone()),
    })
}

/// A wait set in the thread lands its message there later, so the thread stays. This server runs no waits: any stored
/// one that names the thread holds it.
fn wait_named(directory: &std::path::Path, thread: &str) -> bool {
    match std::fs::read(directory.join("waits.json")) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).contains(thread),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

impl Coordinator {
    /// Looks at the due threads after each change the apps are told of.
    pub(super) fn watch_due(self: &Arc<Self>) {
        let Some(reads) = self.reads() else { return };
        let mut updates = reads.app.workspace.updates.subscribe();
        drop(reads);
        let this = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let Some(this) = this.upgrade() else { return };
                this.clone().archive_due().await;
                drop(this);
                if updates.changed().await.is_err() {
                    return;
                }
            }
        });
    }

    fn due_now(&self) -> Vec<Due> {
        let Some(reads) = self.reads() else {
            return Vec::new();
        };
        let now = crate::workspace::now_ms().unwrap_or(0);
        let state = reads.app.workspace.state.lock().expect("workspace lock");
        state.snapshot["bots"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|bot| {
                bot["tasks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(move |task| due(bot, task, now))
            })
            .collect()
    }

    async fn archive_due(self: Arc<Self>) {
        if self.due_now().is_empty() {
            return;
        }
        let (Some(reads), Some(turns)) = (self.reads(), held(&self.turns).clone()) else {
            return;
        };
        let lease = reads.lease.clone().lock_owned().await;
        let _ = tokio::task::spawn_blocking(move || {
            for one in self.due_now() {
                let busy = turns.dispatch.engaged(&one.thread)
                    || bot_of(&reads, &one.bot).is_some_and(|bot| {
                        bot["tasks"].as_array().into_iter().flatten().any(|task| {
                            task["threadId"] == one.thread.as_str() && task["activity"] == "working"
                        })
                    })
                    || self
                        .with_runtime(&reads, &lease, &turns.dispatch, |runtime| {
                            Ok(working(runtime, &one.thread))
                        })
                        .unwrap_or(true);
                if busy || (one.archive.is_some() && wait_named(lease.directory(), &one.thread)) {
                    continue;
                }
                let mut unmarked = Map::new();
                unmarked.insert("openedBy".into(), one.opened);
                let at = (one.bot.as_str(), one.thread.as_str());
                self.change_task(&reads, &turns, &lease, at, unmarked, true);
                if let Some(closed_at) = one.archive {
                    let mut archived = Map::new();
                    archived.insert("archivedAt".into(), json!(closed_at));
                    self.change_task(&reads, &turns, &lease, at, archived, true);
                }
            }
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_due_thread_waits_for_the_person_and_a_kept_one_only_loses_the_mark() {
        let bot = json!({"id": "b"});
        let task = json!({
            "threadId": "t",
            "openedBy": {"kind": "work", "botId": "a", "closesAt": 5},
            "closedBy": {"botId": "a", "at": 5},
        });
        let found = due(&bot, &task, 10).expect("due");
        assert_eq!(found.archive, Some(json!(5)));
        assert!(found.opened.get("closesAt").is_none());
        for (key, value) in [
            ("unread", json!(true)),
            ("activity", json!("waiting-on-you")),
        ] {
            let mut held = task.clone();
            held[key] = value;
            assert!(due(&bot, &held, 10).is_none());
        }
        for (key, value) in [("pinned", json!(true)), ("projectId", json!("p"))] {
            let mut kept = task.clone();
            kept[key] = value;
            kept["unread"] = json!(true);
            assert_eq!(due(&bot, &kept, 10).expect("unmarked").archive, None);
        }
        assert!(due(&bot, &task, 4).is_none());
    }
}
