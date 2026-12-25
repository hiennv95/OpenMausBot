//! One line in the requester's chat once a hand-off has been held a while, naming what holds it (pinned Node
//! server/host/wait-words.ts `createQueuedNotes`).
use super::handoff::{bot_of, name_of, sender_of};
use super::{Coordinator, held, text, thread_of};
use crate::workspace::claude_dispatch::publish_row;
use crate::workspace::history::records;
use crate::workspace::turn_target::TurnTarget;
use omb_backend::runtime_record::Filter;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

/// Long enough that a hand-off held by a turn about to finish says nothing.
const AFTER: Duration = Duration::from_secs(30);
const AGAIN: Duration = Duration::from_secs(2);

impl Coordinator {
    pub(super) fn watch_queued(self: &Arc<Self>, id: String) {
        if !held(&self.watched).insert(id.clone()) {
            return;
        }
        let this = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut wait = AFTER;
            loop {
                tokio::time::sleep(wait).await;
                let Some(this) = this.upgrade() else { return };
                let Some(next) = this.note_queued(id.clone()).await else {
                    return;
                };
                wait = next;
            }
        });
    }

    /// When to look again, or nothing once the line is written or the hand-off no longer waits.
    async fn note_queued(self: Arc<Self>, id: String) -> Option<Duration> {
        let (reads, turns) = (self.reads()?, held(&self.turns).clone()?);
        let lease: tokio::sync::OwnedMutexGuard<WorkspaceLease> =
            reads.lease.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || {
            let (node, parent, running) = self
                .with_runtime(&reads, &lease, &turns.dispatch, |runtime| {
                    let Some(node) = runtime.store().get(&id)? else {
                        return Ok(None);
                    };
                    if !matches!(text(&node, "status"), "queued" | "resume")
                        || node["assignee"]["destination"]["groupId"].is_string()
                    {
                        return Ok(None);
                    }
                    let Some(parent) = node.get("parentId").and_then(|id| id.as_str()) else {
                        return Ok(None);
                    };
                    let parent = runtime.store().get(parent)?;
                    let running = runtime
                        .store()
                        .all(&Filter {
                            non_terminal: true,
                            assignee_thread_id: Some(thread_of(&node).to_owned()),
                            ..Filter::default()
                        })?
                        .iter()
                        .any(|row| text(row, "status") == "running");
                    // Work handed in from another place has no chat here to say it in.
                    Ok(parent
                        .filter(|parent| parent["requester"]["kind"] != "external_runtime")
                        .map(|parent| (node, parent, running)))
                })
                .ok()
                .flatten()?;
            let since = node
                .get("lastProgressAt")
                .and_then(|at| at.as_u64())
                .or_else(|| node.get("createdAt").and_then(|at| at.as_u64()))
                .unwrap_or(0);
            let age = Duration::from_millis(
                crate::workspace::now_ms()
                    .unwrap_or(0)
                    .saturating_sub(since),
            );
            if age < AFTER {
                return Some(AFTER - age);
            }
            let bot_id = node["assignee"]["botId"].as_str().unwrap_or("");
            let thread = thread_of(&node);
            let bot = bot_of(&reads, bot_id);
            let name = bot.as_ref().map_or("?", |bot| name_of(bot));
            let tasks: Vec<&serde_json::Value> = bot
                .iter()
                .filter_map(|bot| bot["tasks"].as_array())
                .flatten()
                .collect();
            let engaged = |thread: &str| turns.dispatch.engaged(thread);
            let busy = tasks
                .iter()
                .filter(|task| task["threadId"].as_str().is_some_and(engaged))
                .count();
            let limit = bot.as_ref().map_or(usize::MAX, |bot| {
                records::bot_limit(bot, records::thread_limit(lease.directory()))
            });
            let line = if running || engaged(thread) {
                format!("{name} hasn't started this yet: an earlier turn in that thread is still running.")
            } else if busy >= limit {
                // Pinned Node says nothing here where a busy thread waits on the person's card; which
                // card it is is not read here, so any such thread keeps this line back.
                let behind_person = tasks.iter().any(|task| {
                    task["activity"] == "waiting-on-you"
                        && task["threadId"].as_str().is_some_and(engaged)
                });
                if behind_person {
                    return Some(AGAIN);
                }
                format!("{name} hasn't started this yet: it's already running {busy} of its {limit} threads at once.")
            } else {
                return Some(AGAIN);
            };
            let parent_thread = thread_of(&parent).to_owned();
            let target = TurnTarget {
                bot_id: parent["assignee"]["botId"].as_str().unwrap_or("").to_owned(),
                thread: parent_thread.clone(),
            };
            let mut body = json!({"kind": "activity"});
            if let Some(bot) = &bot {
                body["from"] = sender_of(bot);
            }
            body["tool"] = json!({"name": line, "ok": true});
            if let Some(title) = tasks
                .iter()
                .find(|task| task["threadId"] == thread)
                .and_then(|task| task["title"].as_str())
            {
                body["threadRef"] = json!({"botId": bot_id, "threadId": thread, "title": title});
            }
            match turns
                .writes
                .writable
                .messages
                .append_activity(&lease, &parent_thread, body)
            {
                Ok(row) => publish_row(
                    &turns.writes,
                    &target,
                    &mut reads.app.workspace.state.lock().expect("workspace lock"),
                    "message",
                    &row,
                    &row,
                ),
                Err(cause) => eprintln!("coordinator: a queued line was not written: {cause}"),
            }
            None
        })
        .await
        .ok()
        .flatten()
    }
}
