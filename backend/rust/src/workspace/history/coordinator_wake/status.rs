//! What a bot reads of the work it handed out: `GET /api/internal/assignment-status` (pinned Node server/index.ts).
use super::{Coordinator, Reads, held, text};
use crate::workspace::claude_dispatch::Dispatch;
use omb_backend::harness_mcp::Calling;
use omb_backend::runtime_record::{Filter, Rec, Runtime};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const WINDOW_MS: u64 = 7 * 24 * 60 * 60 * 1000;
const RECENT: usize = 5;
const PREVIEW: usize = 240;
const POLL: Duration = Duration::from_millis(500);

fn name_of(reads: &Reads, bot: &str) -> String {
    let state = reads.app.workspace.state.lock().expect("workspace lock");
    state.snapshot["bots"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|one| one["id"] == bot)
        .and_then(|one| one["name"].as_str())
        .unwrap_or(bot)
        .to_owned()
}

fn own_chat(reads: &Reads, bot: &str, thread: &str) -> bool {
    let state = reads.app.workspace.state.lock().expect("workspace lock");
    state.snapshot["bots"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|one| one["id"] == bot)
        .and_then(|one| one["tasks"].as_array())
        .is_some_and(|tasks| tasks.iter().any(|task| task["threadId"] == thread))
}

fn shape(reads: &Reads, dispatch: &Dispatch, runtime: &Runtime, row: &Rec) -> Value {
    let bot = row["assignee"]["botId"].as_str().unwrap_or("");
    let mut out = json!({
        "id": row["id"], "botId": bot, "botName": name_of(reads, bot), "status": row["status"],
    });
    for key in ["outcome", "outcomeDetail"] {
        if let Some(value) = row.get(key) {
            out[key] = value.clone();
        }
    }
    out["result"] = row.get("result").cloned().unwrap_or(json!(""));
    if let Some(question) = row.get("question") {
        out["question"] = question.clone();
    }
    out["mode"] = row["mode"].clone();
    out["reply"] = row["reply"].clone();
    if text(row, "status") == "queued" {
        out["waiting"] = json!(if dispatch.engaged(
            row["assignee"]["destination"]["threadId"]
                .as_str()
                .unwrap_or("")
        ) {
            "waiting for an earlier turn in that thread to finish".to_owned()
        } else {
            runtime
                .without_slot(bot)
                .unwrap_or_else(|| "waiting for that teammate to be free".to_owned())
        });
    }
    for key in ["createdAt", "startedAt", "finishedAt"] {
        if let Some(value) = row.get(key) {
            out[key] = value.clone();
        }
    }
    out
}

fn preview(result: &str) -> Option<String> {
    let one = result.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.is_empty() {
        return None;
    }
    let units: Vec<u16> = one.encode_utf16().collect();
    Some(if units.len() <= PREVIEW {
        one
    } else {
        format!("{}…", String::from_utf16_lossy(&units[..PREVIEW - 1]))
    })
}

fn settled(row: &Rec) -> bool {
    matches!(text(row, "status"), "completed" | "failed" | "cancelled")
}

impl Coordinator {
    fn open_for(
        &self,
        reads: &Reads,
        dispatch: &Dispatch,
        runtime: &omb_backend::runtime_record::Runtime,
        thread: &str,
        bot: &str,
        now: u64,
    ) -> std::io::Result<Value> {
        let store = runtime.store();
        let mut outstanding = Vec::new();
        let mut parents = store.all(&Filter {
            non_terminal: true,
            assignee_thread_id: Some(thread.to_owned()),
            ..Filter::default()
        })?;
        parents.sort_by_key(|row| row.get("createdAt").and_then(Value::as_u64));
        let mut children = Vec::new();
        for parent in &parents {
            for child in store.children(text(parent, "id"))? {
                if !settled(&child) && text(&child, "reply") != "none" {
                    children.push(child);
                }
            }
        }
        children.sort_by_key(|row| row.get("createdAt").and_then(Value::as_u64));
        for child in &children {
            outstanding.push(shape(reads, dispatch, runtime, child));
        }
        let since = now.saturating_sub(WINDOW_MS);
        let mut recent: Vec<Rec> = store
            .all(&Filter {
                owner_thread_id: Some(thread.to_owned()),
                open_since: Some(since),
                ..Filter::default()
            })?
            .into_iter()
            .filter(|row| {
                row.contains_key("parentId")
                    && row["requester"]["botId"] == bot
                    && row["requester"]["threadId"] == thread
                    && row
                        .get("finishedAt")
                        .and_then(Value::as_u64)
                        .is_some_and(|at| at >= since)
                    && settled(row)
            })
            .collect();
        recent.sort_by(|a, b| {
            let at = |row: &Rec| row.get("finishedAt").and_then(Value::as_u64).unwrap_or(0);
            at(b)
                .cmp(&at(a))
                .then_with(|| text(a, "id").cmp(text(b, "id")))
        });
        let recent: Vec<Value> = recent
            .iter()
            .take(RECENT)
            .map(|row| {
                let bot = row["assignee"]["botId"].as_str().unwrap_or("");
                let mut item = json!({
                    "id": row["id"], "botId": bot, "botName": name_of(reads, bot),
                    "status": row["status"], "finishedAt": row["finishedAt"],
                });
                if let Some(outcome) = row.get("outcome") {
                    item["outcome"] = outcome.clone();
                }
                if let Some(words) = preview(text(row, "result")) {
                    item["resultPreview"] = json!(words);
                }
                item
            })
            .collect();
        Ok(json!({"outstanding": outstanding, "recentlySettled": recent}))
    }

    pub(in crate::workspace) async fn assignment_status(
        self: &Arc<Self>,
        calling: Calling,
        id: String,
        wait_ms: u64,
        active: &(dyn Fn() -> bool + Send + Sync),
    ) -> (u16, Value) {
        let (Some(reads), Some(turns)) = (self.reads(), held(&self.turns).clone()) else {
            return (503, json!({"error": "The workspace is closing"}));
        };
        if !own_chat(&reads, &calling.bot_id, &calling.thread_id) {
            return (
                403,
                json!({"error": "source conversation does not belong to sender"}),
            );
        }
        let now = || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |at| at.as_millis() as u64)
        };
        let deadline = now() + wait_ms;
        if id.is_empty() {
            let lease = reads.lease.clone().lock_owned().await;
            let (this, here, via, who) =
                (self.clone(), reads.clone(), turns.clone(), calling.clone());
            let read = tokio::task::spawn_blocking(move || {
                this.with_runtime(&here, &lease, &via.dispatch, |runtime| {
                    this.open_for(
                        &here,
                        &via.dispatch,
                        runtime,
                        &who.thread_id,
                        &who.bot_id,
                        now(),
                    )
                })
            })
            .await;
            return match read {
                Ok(Ok(body)) => (200, body),
                _ => (500, json!({"error": "The hand-offs could not be read"})),
            };
        }
        let reply = held(&self.roots)
            .get(&calling.thread_id)
            .filter(|root| root.sent.contains(&id))
            .map(|_| ());
        if reply.is_some() {
            let kind = self
                .row_of(&reads, &turns, &id)
                .await
                .map_or("resume", |row| match text(&row, "reply") {
                    "none" => "none",
                    "poll" => "poll",
                    _ => "resume",
                });
            let returns = match kind {
                "none" => "nothing comes back from it",
                "poll" => "read its result with assignment_status",
                _ => "its result returns to this conversation and resumes you",
            };
            return (
                409,
                json!({
                    "error": format!("Assignment {id} was handed out during this turn. Finish your response now so the teammate can work; {returns}. Do not check or wait for it until a later turn."),
                    "sentThisTurn": true,
                }),
            );
        }
        loop {
            if !active() {
                return (401, json!({"error": "this turn has ended"}));
            }
            let lease = reads.lease.clone().lock_owned().await;
            let (this, here, via, who, want) = (
                self.clone(),
                reads.clone(),
                turns.clone(),
                calling.clone(),
                id.clone(),
            );
            let read = tokio::task::spawn_blocking(move || {
                this.with_runtime(&here, &lease, &via.dispatch, |runtime| {
                    let Some(status) = runtime.status(&want)? else {
                        return Ok((404, json!({"error": "unknown assignment id"})));
                    };
                    let root = runtime.store().get(text(&status.assignment, "rootId"))?;
                    let sent_from = root.as_ref().map(|row| row["assignee"]["destination"]["threadId"].as_str().unwrap_or("").to_owned());
                    if sent_from.as_deref() != Some(who.thread_id.as_str()) {
                        let ours = |thread: &str| own_chat(&here, &who.bot_id, thread);
                        if sent_from.as_deref().is_none_or(|from| !ours(from) || !ours(&who.thread_id)) {
                            return Ok((403, json!({"error": "it was handed off from a room or by another bot; only the conversation that sent it can read it"})));
                        }
                    }
                    let done = settled(&status.assignment);
                    let sent_here = sent_from.as_deref() == Some(who.thread_id.as_str());
                    let mut body = json!({
                        "assignment": shape(&here, &via.dispatch, runtime, &status.assignment),
                        "children": status.children.iter().map(|row| shape(&here, &via.dispatch, runtime, row)).collect::<Vec<_>>(),
                        "inbox": status.inbox.iter().map(omb_backend::runtime_record::InboxRow::json).collect::<Vec<_>>(),
                    });
                    if !sent_here {
                        body["sentElsewhere"] = json!(true);
                    }
                    Ok((if done { 201 } else { 200 }, body))
                })
            })
            .await;
            let (status, body) = match read {
                Ok(Ok(answer)) => answer,
                _ => return (500, json!({"error": "The hand-off could not be read"})),
            };
            if status == 201 || (status == 200 && now() >= deadline) {
                return (200, body);
            }
            if status != 200 {
                return (status, body);
            }
            tokio::time::sleep(POLL).await;
        }
    }

    async fn row_of(
        self: &Arc<Self>,
        reads: &Reads,
        turns: &Arc<super::Turns>,
        id: &str,
    ) -> Option<Rec> {
        let lease = reads.lease.clone().lock_owned().await;
        let (here, via, want) = (reads.clone(), turns.clone(), id.to_owned());
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            this.with_runtime(&here, &lease, &via.dispatch, |runtime| {
                runtime.store().get(&want)
            })
            .ok()
            .flatten()
        })
        .await
        .ok()
        .flatten()
    }
}
