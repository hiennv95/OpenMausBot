//! What a bot reads of the work it handed out: `GET /api/internal/assignment-status` (pinned Node server/index.ts).
use super::handoff::bot_of;
use super::{Coordinator, Reads, held, text};
use crate::workspace::claude_dispatch::Dispatch;
use crate::workspace::history::records;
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

fn shape(reads: &Reads, dispatch: &Dispatch, row: &Rec) -> Value {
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
        out["waiting"] = json!(queued_reason(reads, dispatch, row, None));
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

/// `recentlySettledFor` of pinned Node server/assignment-recent.ts: the last hand-offs of this conversation that ended and
/// that `readable` lets the caller see.
pub(super) fn recently_settled(
    reads: &Reads,
    runtime: &Runtime,
    (thread, bot): (&str, &str),
    now: u64,
    readable: &dyn Fn(&Rec) -> bool,
) -> std::io::Result<Vec<Value>> {
    let since = now.saturating_sub(WINDOW_MS);
    let mut recent: Vec<Rec> = runtime
        .store()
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
                && readable(row)
        })
        .collect();
    recent.sort_by(|a, b| {
        let at = |row: &Rec| row.get("finishedAt").and_then(Value::as_u64).unwrap_or(0);
        at(b)
            .cmp(&at(a))
            .then_with(|| text(a, "id").cmp(text(b, "id")))
    });
    Ok(recent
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
        .collect())
}

/// `createQueuedReason` of pinned Node server/host/queued-reason.ts. `titles` names the bot's own busy threads, for that bot
/// alone: anyone else is told how many run.
pub(super) fn queued_reason(
    reads: &Reads,
    dispatch: &Dispatch,
    row: &Rec,
    titles: Option<&dyn Fn(&str) -> Option<String>>,
) -> String {
    const FREE: &str = "waiting for that teammate to be free";
    let destination = &row["assignee"]["destination"];
    if destination["groupId"].is_string() {
        return FREE.to_owned();
    }
    let thread = destination["threadId"].as_str().unwrap_or("");
    if dispatch.engaged(thread) {
        return "waiting for an earlier turn in that thread to finish".to_owned();
    }
    let Some(bot) = bot_of(reads, row["assignee"]["botId"].as_str().unwrap_or("")) else {
        return FREE.to_owned();
    };
    let busy: Vec<&str> = busy_threads(&bot, dispatch);
    let limit = records::bot_limit(&bot, records::thread_limit(&reads.history.directory));
    if busy.len() < limit {
        return FREE.to_owned();
    }
    if let Some((kind, title)) = behind_person(reads, &bot, thread, &busy) {
        return format!(
            "waiting for a free slot: that teammate is waiting on the person's {kind} in its thread {}; tell the person to open it",
            json!(title)
        );
    }
    let named: Vec<String> = titles.map_or_else(Vec::new, |title| {
        busy.iter()
            .filter_map(|thread| title(thread))
            .map(|title| json!(title).to_string())
            .collect()
    });
    let which = if named.is_empty() {
        String::new()
    } else {
        format!(": {}", named.join(", "))
    };
    format!(
        "waiting for a free thread slot: {} is already running {} of {limit} threads at once{which}",
        name_of(reads, bot["id"].as_str().unwrap_or("")),
        busy.len()
    )
}

fn busy_threads<'a>(bot: &'a Value, dispatch: &Dispatch) -> Vec<&'a str> {
    bot["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|task| task["threadId"].as_str())
        .filter(|thread| dispatch.engaged(thread))
        .collect()
}

/// `queuedBehindPerson`: what one of a full bot's running threads waits on the person for, and that thread's title.
pub(super) fn behind_person(
    reads: &Reads,
    bot: &Value,
    queued: &str,
    busy: &[&str],
) -> Option<(&'static str, String)> {
    bot["tasks"].as_array()?.iter().find_map(|task| {
        let thread = task["threadId"].as_str()?;
        if thread == queued || task["activity"] != "waiting-on-you" || !busy.contains(&thread) {
            return None;
        }
        let path = reads.history.full(thread).ok()?.active_branch();
        let kind = match crate::workspace::inbox::open_person_wait(&path)? {
            "question" => "answer",
            kind => kind,
        };
        Some((
            kind,
            stored_title(&reads.history.directory, bot["id"].as_str()?, thread)
                .unwrap_or_else(|| task["title"].as_str().unwrap_or("").to_owned()),
        ))
    })
}

/// The title the store keeps: the apps are shown another for a main conversation nobody named.
fn stored_title(directory: &std::path::Path, bot: &str, thread: &str) -> Option<String> {
    let bots =
        omb_backend::registry::read_part(directory, omb_backend::registry::Part::Bots).ok()?;
    bots.as_array()?.iter().find(|one| one["id"] == bot)?["tasks"]
        .as_array()?
        .iter()
        .find(|task| task["threadId"] == thread)?["title"]
        .as_str()
        .map(str::to_owned)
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
            outstanding.push(shape(reads, dispatch, child));
        }
        let recent = recently_settled(reads, runtime, (thread, bot), now, &|_| true)?;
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
                        "assignment": shape(&here, &via.dispatch, &status.assignment),
                        "children": status.children.iter().map(|row| shape(&here, &via.dispatch, row)).collect::<Vec<_>>(),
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
